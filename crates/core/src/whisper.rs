//! Local speech recognition with whisper.cpp on the compute plan's device. Returns phrases on the clean timeline (the
//! audio given is the clean audio). A GPU failure retries on the CPU (and later plans go there directly); a cancel does
//! not retry.

use std::ffi::{c_int, c_void};
use std::path::Path;
use std::sync::{Arc, Mutex};

use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

use crate::compute::{self, Backend, Plan};
use crate::media::{self, SPEECH_RATE};

#[derive(Debug, Clone)]
pub struct Phrase {
    pub clean_start: f64,
    pub clean_end: f64,
    pub text: String,
}

pub struct Request<'a> {
    pub wav: &'a Path,
    pub model: &'a Path,
    /// "auto" or a language code
    pub language: &'a str,
    pub vocabulary: &'a str,
}

#[derive(Debug)]
pub enum Error {
    Cancelled,
    Failed(String),
}

/// One loaded model per (file, gpu): loading large-v3-turbo takes seconds, a second lesson reuses it.
static MODEL: Mutex<Option<(String, bool, Arc<WhisperContext>)>> = Mutex::new(None);

/// Free the cached model. The app calls it before quitting: a model still loaded when the process exits makes ggml's
/// Metal teardown assert (and macOS report a crash on every quit).
pub fn unload() {
    MODEL.lock().unwrap().take();
}

fn context(model: &Path, gpu: bool) -> Result<Arc<WhisperContext>, Error> {
    let key = model.to_string_lossy().into_owned();
    let mut slot = MODEL.lock().unwrap();
    if let Some((k, g, ctx)) = slot.as_ref() {
        if *k == key && *g == gpu {
            return Ok(ctx.clone());
        }
    }
    let mut params = WhisperContextParameters::default();
    params.use_gpu(gpu);
    params.flash_attn(gpu); // ~11% faster on Metal, same text
    let ctx = Arc::new(WhisperContext::new_with_params(&key, params).map_err(|e| Error::Failed(format!("Whisper model: {e:?}")))?);
    *slot = Some((key, gpu, ctx.clone()));
    Ok(ctx)
}

pub fn transcribe(
    req: &Request,
    plan: &Plan,
    cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    progress: Arc<dyn Fn(f64) + Send + Sync>,
) -> Result<Vec<Phrase>, Error> {
    let (samples, rate) = media::read_wav_mono(req.wav).map_err(|e| Error::Failed(e.to_string()))?;
    if rate != SPEECH_RATE {
        return Err(Error::Failed(format!("Whisper needs {SPEECH_RATE} Hz audio, got {rate}")));
    }
    let gpu = plan.backend != Backend::Cpu;
    match run(req, &samples, gpu, plan.threads, cancelled.clone(), progress.clone()) {
        Err(Error::Failed(e)) if gpu && !cancelled() => {
            compute::mark_failed(&e);
            run(req, &samples, false, plan.threads, cancelled, progress)
        }
        other => other,
    }
}

fn run(
    req: &Request,
    samples: &[f32],
    gpu: bool,
    threads: usize,
    cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    progress: Arc<dyn Fn(f64) + Send + Sync>,
) -> Result<Vec<Phrase>, Error> {
    let ctx = context(req.model, gpu)?;
    let mut state = ctx.create_state().map_err(|e| Error::Failed(format!("{e:?}")))?;
    let mut p = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    p.set_n_threads(threads as i32);
    if req.language != "auto" && !req.language.is_empty() {
        p.set_language(Some(req.language));
    } else {
        p.set_language(Some("auto"));
    }
    if !req.vocabulary.trim().is_empty() {
        p.set_initial_prompt(req.vocabulary.trim());
    }
    p.set_print_progress(false);
    p.set_print_realtime(false);
    p.set_print_special(false);
    p.set_print_timestamps(false);
    // Silero already removed the long pauses; no carry-over between windows keeps a hallucination from repeating
    p.set_no_context(true);
    p.set_suppress_nst(true);
    // Our own trampolines: whisper-rs 0.16's *_callback_safe store a Box<Box<dyn FnMut>> but read it back as the closure
    // type, so every call from whisper.cpp ran garbage (random SIGSEGV/SIGBUS mid-recognition; see docs/BUGS.md B4).
    let callbacks = Box::new(Callbacks { cancelled: cancelled.clone(), progress: progress.clone() });
    let data = &*callbacks as *const Callbacks as *mut c_void;
    unsafe {
        p.set_abort_callback(Some(abort_trampoline));
        p.set_abort_callback_user_data(data);
        let progress_fn: unsafe extern "C" fn(*mut c_void, *mut c_void, c_int, *mut c_void) = progress_trampoline;
        p.set_progress_callback(std::mem::transmute(Some(progress_fn))); // same ABI: the context and state are pointers
        p.set_progress_callback_user_data(data);
    }
    let result = state.full(p, samples);
    drop(callbacks); // after full(): whisper.cpp no longer calls them
    if cancelled() {
        return Err(Error::Cancelled);
    }
    result.map_err(|e| Error::Failed(format!("{e:?}")))?;
    let mut out = Vec::new();
    for seg in state.as_iter() {
        let text = seg.to_str_lossy().map(|t| t.trim().to_string()).unwrap_or_default();
        if text.is_empty() {
            continue;
        }
        // centiseconds
        out.push(Phrase { clean_start: seg.start_timestamp() as f64 / 100.0, clean_end: seg.end_timestamp() as f64 / 100.0, text });
    }
    progress(1.0);
    Ok(out)
}

struct Callbacks {
    cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    progress: Arc<dyn Fn(f64) + Send + Sync>,
}

/// whisper.cpp asks between computations whether to stop. A panic must not cross into C: it counts as "go on".
unsafe extern "C" fn abort_trampoline(data: *mut c_void) -> bool {
    let cb = unsafe { &*(data as *const Callbacks) };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (cb.cancelled)())).unwrap_or(false)
}

unsafe extern "C" fn progress_trampoline(_ctx: *mut c_void, _state: *mut c_void, pct: c_int, data: *mut c_void) {
    let cb = unsafe { &*(data as *const Callbacks) };
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (cb.progress)(pct as f64 / 100.0)));
}
