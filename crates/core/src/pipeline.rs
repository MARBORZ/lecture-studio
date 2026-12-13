//! The processing pipeline: one recording -> a lesson. Steps run one job at a time on a worker thread (Whisper and
//! FFmpeg fill the machine anyway); within a job the video encode and the transcription run at once when that pays off
//! (recognition on a GPU, not in quiet mode). Progress maps each step's fraction onto the job's percentage.
//!
//!   extract    16 kHz WAV (speech detection, Whisper) and 48 kHz WAV (the clean MP3), the frame rate
//!   vad        Silero speech spans, snapped to video frames so audio and video cut identically
//!   audio      clean_speech.mp3 + time_map.json (or the recording's own timeline: no cutting / "original")
//!   video      jump-cut or compressed video, or the original file kept as is
//!   transcribe Whisper on the clean speech -> segments.json and the derived files
//!   audit      the notes, by the chosen AI provider (ai::audit, or Gemini from the video)
//!   save       the lesson row

use std::path::PathBuf;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::compute::{self, Backend};
use crate::fs::{remove_dir, remove_file, write_json, write_text};
use crate::jobs::{self, Kind, Stage, Stats, Status};
use crate::media::{self, PLAYBACK_RATE, SPEECH_RATE};
use crate::models::{INBOX_ID, Lesson, LessonStatus, OriginalKind, SCHEMA_VERSION, Segment};
use crate::models_store;
use crate::settings::{AuditMode, AuditSource, PipelineDefaults, Transcriber, VideoOutput, store};
use crate::storage::{LessonFiles, Lessons, artifacts as a};
use crate::timeline::{MapEntry, Span, TimeMap, frame_snap};
use crate::transcripts;
use crate::tr;
use crate::vad::{self, VadOptions};
use crate::whisper;

/// Per-job options: the pipeline defaults plus where the recording comes from and where the lesson goes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobOptions {
    #[serde(flatten)]
    pub pipeline: PipelineDefaults,
    #[serde(default)]
    pub lesson_title: String,
    #[serde(default = "inbox")]
    pub project_id: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub local_path: Option<String>,
    #[serde(default)]
    pub export_after: bool,
}

fn inbox() -> String {
    INBOX_ID.into()
}

impl JobOptions {
    pub fn from_value(v: serde_json::Value) -> Self {
        let pipeline = PipelineDefaults::from_value(v.clone());
        let mut o: JobOptions = serde_json::from_value(v).unwrap_or(JobOptions {
            pipeline: PipelineDefaults::default(),
            lesson_title: String::new(),
            project_id: inbox(),
            notes: String::new(),
            local_path: None,
            export_after: false,
        });
        o.pipeline = pipeline; // validated and made consistent
        o
    }
}

#[derive(Debug)]
pub enum StepError {
    Cancelled,
    Failed(String),
}

impl<E: std::fmt::Display> From<E> for StepError {
    fn from(e: E) -> Self {
        Self::Failed(e.to_string())
    }
}

type StepResult<T = ()> = Result<T, StepError>;


/// State shared by the steps of one job.
pub struct JobContext {
    pub job_id: String,
    pub options: JobOptions,
    pub media_path: Option<PathBuf>,
    pub is_uploaded: bool,
    pub lesson: Option<Lesson>,
    pub lesson_dir: PathBuf,
    pub raw_wav: PathBuf,
    pub playback_wav: PathBuf,
    pub work_dir: PathBuf,
    pub fps: Option<f64>,
    pub orig_duration: f64,
    pub clean_duration: f64,
    pub spans: Vec<Span>,
    pub time_map: TimeMap,
    pub segments: Vec<Segment>,
    pub stats: Stats,
    pub warnings: Vec<String>,
    pub speech_language: String,
    pub audit_language: String,
    pub original_file: String,
    pub original_kind: OriginalKind,
}

impl JobContext {
    pub fn new(job_id: &str, options: JobOptions, media_path: Option<PathBuf>, is_uploaded: bool, lesson: Option<Lesson>) -> std::io::Result<Self> {
        let paths = store::paths();
        paths.ensure()?;
        let lesson_dir = paths.lesson_dir(lesson.as_ref().map_or(job_id, |l| l.job_id.as_str()));
        std::fs::create_dir_all(&lesson_dir)?;
        let work_dir = paths.temp().join(format!("{job_id}_work"));
        std::fs::create_dir_all(&work_dir)?;
        Ok(Self {
            job_id: job_id.into(),
            raw_wav: paths.temp().join(format!("{job_id}_raw.wav")),
            playback_wav: paths.temp().join(format!("{job_id}_playback.wav")),
            work_dir,
            lesson_dir,
            fps: None,
            orig_duration: 0.0,
            clean_duration: lesson.as_ref().map_or(0.0, |l| l.clean_duration_sec),
            spans: Vec::new(),
            time_map: TimeMap::default(),
            segments: Vec::new(),
            stats: Stats::default(),
            warnings: Vec::new(),
            speech_language: lesson.as_ref().map(|l| l.speech_language.clone()).unwrap_or_default(),
            audit_language: lesson.as_ref().map(|l| l.audit_language.clone()).unwrap_or_default(),
            original_file: lesson.as_ref().map(|l| l.original_file.clone()).unwrap_or_default(),
            original_kind: lesson.as_ref().map(|l| l.original_kind).unwrap_or_default(),
            options,
            media_path,
            is_uploaded,
            lesson,
        })
    }

    /// Steps add warnings; the job shows all of them (one step must not hide another's).
    pub fn warn(&mut self, message: String) {
        tracing::warn!("[{}] {message}", self.job_id);
        self.warnings.push(message);
    }

    pub fn cancelled(&self) -> bool {
        jobs::cancel_requested(&self.job_id)
    }

    fn check(&self) -> StepResult {
        if self.cancelled() { Err(StepError::Cancelled) } else { Ok(()) }
    }

    fn has_video_source(&self) -> bool {
        self.fps.is_some()
    }

    /// Whisper's input on the clean timeline: cut from the job's 16 kHz WAV, or (re-recognition of a saved lesson)
    /// extracted from its clean audio, which already is on the clean timeline.
    fn speech_wav(&mut self) -> Result<PathBuf, StepError> {
        let out = self.work_dir.join("speech16.wav");
        if out.is_file() {
            return Ok(out);
        }
        if self.raw_wav.is_file() {
            let spans = if self.options.pipeline.cut_silence { self.spans.clone() } else { Vec::new() };
            media::clean_speech_wav(&self.raw_wav, &spans, &out)?;
            return Ok(out);
        }
        let source = self.lesson.as_ref().and_then(|l| LessonFiles::media(l, false)).ok_or_else(|| StepError::Failed(tr!("step.no_speech_audio")))?;
        media::extract_wav(&source, &out, SPEECH_RATE, false)?;
        Ok(out)
    }

    fn cleanup(&self) {
        // a new lesson that was never saved (cancelled, failed) leaves no half-made folder behind
        if self.lesson.is_none() {
            remove_dir(&self.lesson_dir);
        }
        remove_file(&self.raw_wav);
        remove_file(&self.playback_wav);
        remove_dir(&self.work_dir);
        if self.is_uploaded
            && let Some(p) = &self.media_path {
                remove_file(p);
            }
    }
}

pub type Progress<'a> = &'a (dyn Fn(f64, &str) + Sync);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    Extract,
    Vad,
    Audio,
    Video,
    Transcribe { strict: bool },
    Audit { strict: bool },
    Save,
}

impl StepKind {
    pub fn stage(self) -> Stage {
        match self {
            Self::Extract => Stage::Extract,
            Self::Vad => Stage::Vad,
            Self::Audio => Stage::Audio,
            Self::Video => Stage::Video,
            Self::Transcribe { .. } => Stage::Transcribe,
            Self::Audit { .. } => Stage::Audit,
            Self::Save => Stage::Save,
        }
    }

    fn weight(self) -> f64 {
        match self {
            Self::Extract | Self::Audio => 1.0,
            Self::Vad => 2.0,
            Self::Video => 6.0,
            Self::Transcribe { .. } => 5.0,
            Self::Audit { .. } => 3.0,
            Self::Save => 0.5,
        }
    }

    /// Expected to run for these options (a video step for a file without video is skipped at run time).
    fn planned(self, o: &PipelineDefaults) -> bool {
        match self {
            Self::Vad => o.cut_silence,
            Self::Video => o.video != VideoOutput::None,
            Self::Transcribe { .. } => o.transcriber != Transcriber::None,
            Self::Audit { .. } => o.audit != crate::settings::AuditProvider::None,
            _ => true,
        }
    }

    fn enabled(self, ctx: &JobContext) -> bool {
        let o = &ctx.options.pipeline;
        match self {
            Self::Video => o.video == VideoOutput::Original || (matches!(o.video, VideoOutput::Clean | VideoOutput::Compressed) && ctx.has_video_source()),
            other => other.planned(o),
        }
    }

    /// May run on a second thread next to the video encode (after the steps before it on that thread). Recognition
    /// only when it is not on the CPU (Gemini works in the cloud; a GPU leaves the cores to FFmpeg: Whisper on the
    /// CPU and x264 would only slow each other down). The audit only from the transcript (an audit from video watches
    /// the finished clean video). Never in quiet mode.
    fn beside_video(self, o: &PipelineDefaults) -> bool {
        if store::get().compute.quiet {
            return false;
        }
        match self {
            Self::Transcribe { .. } => transcribe_beside_video(o),
            Self::Audit { .. } => o.audit_source == AuditSource::Transcript,
            _ => false,
        }
    }
}

fn transcribe_beside_video(o: &PipelineDefaults) -> bool {
    let c = store::get().compute;
    !c.quiet && (o.transcriber == Transcriber::Gemini || compute::plan(c.device, c.cpu_threads, c.quiet).backend != Backend::Cpu)
}

/// The steps a job runs, in order. When recognition cannot run next to the video encode but the audit can, the
/// transcript comes first, so that the audit (network, not CPU) runs while the video is encoded.
fn order(steps: &[StepKind], o: &PipelineDefaults) -> Vec<StepKind> {
    let mut v: Vec<StepKind> = steps.iter().copied().filter(|s| s.planned(o)).collect();
    let at = |v: &[StepKind], k: fn(&StepKind) -> bool| v.iter().position(k);
    if let (Some(vi), Some(ti), Some(_)) = (at(&v, |s| *s == StepKind::Video), at(&v, |s| matches!(s, StepKind::Transcribe { .. })), at(&v, |s| matches!(s, StepKind::Audit { .. })))
        && ti == vi + 1
        && !transcribe_beside_video(o)
        && (StepKind::Audit { strict: false }).beside_video(o)
    {
        v.swap(vi, ti);
    }
    v
}

pub const PROCESS: [StepKind; 7] =
    [StepKind::Extract, StepKind::Vad, StepKind::Audio, StepKind::Video, StepKind::Transcribe { strict: false }, StepKind::Audit { strict: false }, StepKind::Save];
pub const TRANSCRIBE: [StepKind; 3] = [StepKind::Transcribe { strict: true }, StepKind::Audit { strict: false }, StepKind::Save];
pub const AUDIT: [StepKind; 2] = [StepKind::Audit { strict: true }, StepKind::Save];

// ---------------------------------------------------------------- steps

fn extract(ctx: &mut JobContext, progress: Progress) -> StepResult {
    progress(0.0, &tr!("step.extract"));
    let input = ctx.media_path.clone().ok_or_else(|| StepError::Failed(tr!("file.not_found")))?;
    media::check_input(&input)?;
    let o = ctx.options.pipeline.clone();
    ctx.fps = if o.video != VideoOutput::None { media::probe_video(&input) } else { None };
    ctx.orig_duration = media::extract_wav(&input, &ctx.raw_wav, SPEECH_RATE, o.enhance_audio)?;
    ctx.check()?;
    if o.keeps_audio_file() {
        progress(0.5, &tr!("step.extract"));
        media::extract_wav(&input, &ctx.playback_wav, PLAYBACK_RATE, o.enhance_audio)?;
    }
    ctx.stats.orig_duration_sec = (ctx.orig_duration * 1000.0).round() / 1000.0;
    ctx.stats.fps = (ctx.fps.unwrap_or(0.0) * 1000.0).round() / 1000.0;
    Ok(())
}

fn model_progress<'a>(progress: Progress<'a>, what: &str) -> impl Fn(u64, u64) + 'a {
    let what = what.to_string();
    move |done, total| {
        if total > 0 {
            progress(0.0, &format!("{what}: {:.0} / {:.0} MB", done as f64 / 1048576.0, total as f64 / 1048576.0));
        }
    }
}

fn detect(ctx: &mut JobContext, progress: Progress) -> StepResult {
    progress(0.0, &tr!("step.vad"));
    let id = ctx.job_id.clone();
    let model = models_store::ensure_silero(&model_progress(progress, "Silero VAD"), &|| jobs::cancel_requested(&id))?;
    let o = &ctx.options.pipeline;
    let c = store::get().compute;
    let threads = compute::plan(c.device, c.cpu_threads, c.quiet).threads as i32;
    let spans = vad::detect_speech(
        &ctx.raw_wav,
        &model,
        &VadOptions { threshold: o.vad_threshold as f32, min_silence_ms: o.min_silence_ms as i32, speech_pad_ms: o.speech_pad_ms as i32, threads },
    )?;
    // the same frame-aligned spans drive audio and video, so both clean timelines match exactly
    ctx.spans = frame_snap(&spans, ctx.fps, Some(ctx.orig_duration));
    Ok(())
}

fn audio(ctx: &mut JobContext, progress: Progress) -> StepResult {
    if ctx.spans.is_empty() {
        ctx.spans = vec![(0.0, ctx.orig_duration)]; // nothing cut
    }
    let o = ctx.options.pipeline.clone();
    let (time_map, clean): (Vec<MapEntry>, f64) = if o.keeps_audio_file() {
        progress(0.0, &tr!(if o.cut_silence { "step.clean_audio" } else { "step.compress_audio" }));
        let r = media::clean_audio(&ctx.playback_wav, &ctx.lesson_dir.join(a::AUDIO), &ctx.spans, &ctx.work_dir)?;
        (r.time_map, r.clean_duration_sec)
    } else {
        // the original recording plays as is: no audio copy, the timeline is the file's own
        (vec![MapEntry { segment_index: 0, orig_start: 0.0, orig_end: ctx.orig_duration, clean_start: 0.0, clean_end: ctx.orig_duration }], ctx.orig_duration)
    };
    write_json(&ctx.lesson_dir.join(a::TIME_MAP), &time_map)?;
    ctx.stats.speech_segments_count = time_map.len();
    ctx.time_map = TimeMap::new(time_map);
    ctx.clean_duration = clean;
    ctx.stats.clean_duration_sec = clean;
    ctx.stats.saved_percent = if ctx.orig_duration > 0.0 { ((ctx.orig_duration - clean) / ctx.orig_duration * 1000.0).round() / 10.0 } else { 0.0 };
    Ok(())
}

fn video(ctx: &mut JobContext, progress: Progress) -> StepResult {
    if ctx.options.pipeline.video == VideoOutput::Original {
        return keep_original(ctx, progress);
    }
    let o = ctx.options.pipeline.clone();
    let c = store::get().compute;
    let plan = compute::plan(c.device, c.cpu_threads, c.quiet);
    let encoder = media::pick_encoder(plan.backend == Backend::Cuda);
    let label = tr!(if encoder == media::Encoder::Nvenc { "step.encoder_gpu" } else { "step.encoder_cpu" });
    let what = tr!(if o.video == VideoOutput::Clean { "step.video_edit" } else { "step.video_compress" });
    let resolution = serde_json::to_value(o.video_resolution).unwrap();
    progress(0.0, &tr!("step.video_progress", what = what, encoder = label, crf = o.video_crf, resolution = resolution.as_str().unwrap_or("")));
    let spans = if o.cut_silence { ctx.spans.clone() } else { Vec::new() }; // [] = the whole video, nothing cut
    let input = ctx.media_path.clone().unwrap();
    let job = media::VideoJob { crf: o.video_crf, resolution: o.video_resolution, encoder, threads: if plan.quiet { plan.threads } else { 0 }, fps: ctx.fps };
    // the encode on a thread of its own: FFmpeg reports how much is written, this one shows it (and a cancel kills it)
    let line = tr!("step.video_progress", what = what, encoder = label, crf = o.video_crf, resolution = resolution.as_str().unwrap_or(""));
    let cell = Arc::new(std::sync::atomic::AtomicU64::new(0f64.to_bits()));
    let expected = if spans.is_empty() { ctx.orig_duration } else { ctx.clean_duration };
    let id = ctx.job_id.clone();
    let watch = media::Watch { cancelled: Arc::new(move || jobs::cancel_requested(&id)), progress: Some((cell.clone(), expected)) };
    let (output, work_dir) = (ctx.lesson_dir.join(a::VIDEO), ctx.work_dir.clone());
    let outcome = std::thread::scope(|scope| {
        let h = scope.spawn(|| media::watched(watch, || job.process(&input, &output, &spans, &work_dir)));
        while !h.is_finished() {
            std::thread::sleep(std::time::Duration::from_millis(500));
            progress(media::fraction(&cell).min(0.99), &line);
        }
        h.join().unwrap()
    });
    if outcome.is_err() && ctx.cancelled() {
        let _ = std::fs::remove_file(&output);
        return Err(StepError::Cancelled);
    }
    match outcome {
        Ok(r) => {
            ctx.stats.has_video = true;
            ctx.stats.orig_video_size_mb = r.orig_size_mb;
            ctx.stats.clean_video_size_mb = r.clean_size_mb;
            ctx.stats.video_saved_percent = r.saved_percent;
            ctx.stats.video_encoder = r.encoder.name().into();
            ctx.stats.av_drift_sec = ((r.duration_sec - ctx.clean_duration) * 1000.0).round() / 1000.0;
            if ctx.stats.av_drift_sec.abs() > 0.5 {
                let drift = format!("{:+.2}", ctx.stats.av_drift_sec);
                ctx.warn(tr!("step.av_drift", drift = drift));
            }
        }
        Err(e) => ctx.warn(tr!("step.video_failed", error = e)),
    }
    Ok(())
}

fn keep_original(ctx: &mut JobContext, progress: Progress) -> StepResult {
    progress(0.0, &tr!("step.keep_original"));
    let source = ctx.media_path.clone().unwrap();
    if ctx.is_uploaded {
        // an upload is already a copy: move it into the lesson (same disk, no second copy)
        let ext = source.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        let name = format!("original.{ext}");
        std::fs::rename(&source, ctx.lesson_dir.join(&name))?;
        ctx.is_uploaded = false;
        ctx.original_file = name;
    } else {
        ctx.original_file = source.canonicalize().unwrap_or(source).to_string_lossy().into_owned(); // Eco: stays where it is
    }
    ctx.original_kind = if ctx.has_video_source() { OriginalKind::Video } else { OriginalKind::Audio };
    ctx.stats.has_video = ctx.has_video_source();
    let problem = media::browser_playback_problem(&LessonFiles::original_of(&ctx.lesson_dir, &ctx.original_file));
    if !problem.is_empty() {
        ctx.warn(tr!("step.original_unplayable", problem = problem));
    }
    Ok(())
}

fn transcribe(ctx: &mut JobContext, progress: Progress, strict: bool) -> StepResult {
    match transcribe_inner(ctx, progress) {
        Err(StepError::Failed(e)) if !strict => {
            ctx.segments.clear();
            ctx.warn(tr!("step.transcript_failed", error = e));
            Ok(())
        }
        other => other,
    }
}

fn transcribe_inner(ctx: &mut JobContext, progress: Progress) -> StepResult {
    let o = ctx.options.pipeline.clone();
    let s = store::get();
    if o.transcriber == Transcriber::Gemini {
        return transcribe_gemini(ctx, progress);
    }
    let plan = compute::plan(s.compute.device, s.compute.cpu_threads, s.compute.quiet);
    let where_ = match plan.backend {
        Backend::Cuda => format!("GPU {}", plan.gpu_name),
        Backend::Apple => "GPU Apple".into(),
        Backend::Cpu => tr!("step.cpu_threads", n = plan.threads),
    };
    let id = ctx.job_id.clone();
    let model = models_store::ensure_whisper(&s.ai.whisper_model, &model_progress(progress, &format!("Whisper {}", s.ai.whisper_model)), &|| jobs::cancel_requested(&id))?;
    ctx.check()?;
    let wav = ctx.speech_wav()?;
    progress(0.0, &tr!("step.transcribe_whisper", model = s.ai.whisper_model, where = where_));
    let cancel_id = ctx.job_id.clone();
    let cancelled: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || jobs::cancel_requested(&cancel_id));
    // whisper reports progress from its own thread: hand it over through a channel-less shared cell
    let last = Arc::new(Mutex::new(0.0f64));
    let last_cb = last.clone();
    let on_progress: Arc<dyn Fn(f64) + Send + Sync> = Arc::new(move |f| *last_cb.lock().unwrap() = f);
    let req = whisper::Request { wav: &wav, model: &model, language: &o.language, vocabulary: &o.custom_vocabulary };
    let raw = std::thread::scope(|scope| {
        // whisper.cpp needs more stack than a thread's default 2 MB (SIGBUS otherwise)
        let worker = std::thread::Builder::new()
            .stack_size(BIG_STACK)
            .spawn_scoped(scope, || whisper::transcribe(&req, &plan, cancelled.clone(), on_progress.clone()))
            .expect("whisper thread");
        while !worker.is_finished() {
            let f = *last.lock().unwrap();
            progress(f, &tr!("step.transcribe_pct", pct = (f * 100.0) as i64));
            std::thread::sleep(std::time::Duration::from_millis(400));
        }
        worker.join().unwrap()
    });
    let raw = match raw {
        Ok(r) => r,
        Err(whisper::Error::Cancelled) => return Err(StepError::Cancelled),
        Err(whisper::Error::Failed(e)) => return Err(StepError::Failed(e)),
    };
    ctx.segments = transcripts::from_clean(&raw, &ctx.time_map);
    transcripts::write_all(&ctx.lesson_dir, &ctx.segments)?;
    // the lecture's language: as set for the job, else read from the transcript (decides "recording" audits)
    ctx.speech_language = if o.language == "ru" || o.language == "en" {
        o.language.clone()
    } else {
        transcripts::detect_language(&ctx.segments.iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join(" "))
    };
    Ok(())
}

/// Phrases from Gemini: the clean audio goes to the cloud (a compact MP3, never the 16 kHz WAV).
fn transcribe_gemini(ctx: &mut JobContext, progress: Progress) -> StepResult {
    let o = ctx.options.pipeline.clone();
    let s = store::get();
    let key = crate::settings::api_key(&s, crate::settings::Provider::Gemini);
    if key.is_empty() {
        return Err(StepError::Failed(tr!("ai.no_key", provider = "Gemini")));
    }
    let own_mp3 = ctx.lesson_dir.join(a::AUDIO);
    let audio = if own_mp3.is_file() {
        own_mp3
    } else {
        let wav = ctx.speech_wav()?; // Eco: no MP3 of its own, the cloud gets a compact copy
        std::fs::create_dir_all(&ctx.work_dir)?;
        media::encode_mp3(&wav, &ctx.work_dir.join("speech.mp3"), "64k")?
    };
    progress(0.0, &tr!("step.transcribe_gemini", model = s.ai.gemini_model));
    let gemini = crate::ai::providers::gemini::Gemini { key, model: s.ai.gemini_model.clone() };
    let id = ctx.job_id.clone();
    let raw = gemini
        .transcribe(&audio, ctx.clean_duration, &ctx.work_dir.join("gemini"), &o.language, &o.custom_vocabulary, &|| jobs::cancel_requested(&id), &|f| {
            progress(f, &tr!("step.transcribe_pct", pct = (f * 100.0) as i64))
        })
        .map_err(|e| match e {
            crate::ai::AiError::Cancelled => StepError::Cancelled,
            e => StepError::Failed(e.to_string()),
        })?;
    ctx.segments = transcripts::from_clean(&raw, &ctx.time_map);
    transcripts::write_all(&ctx.lesson_dir, &ctx.segments)?;
    ctx.speech_language = if o.language == "ru" || o.language == "en" {
        o.language.clone()
    } else {
        transcripts::detect_language(&ctx.segments.iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join(" "))
    };
    Ok(())
}

fn audit(ctx: &mut JobContext, progress: Progress, strict: bool) -> StepResult {
    let o = ctx.options.pipeline.clone();
    let provider = o.audit.provider().map(|p| p.as_str().to_string()).unwrap_or_default();
    let s = store::get();
    let ui = serde_json::to_value(s.ui_language).unwrap().as_str().unwrap_or("ru").to_string();
    let choice = serde_json::to_value(o.output_language).unwrap().as_str().unwrap_or("interface").to_string();
    let language = transcripts::resolve_language(&choice, &ui, &ctx.speech_language);
    ctx.audit_language = language.clone();
    let fail = |ctx: &mut JobContext, e: String, label: String| -> StepResult {
        if strict {
            return Err(StepError::Failed(e));
        }
        ctx.warn(format!("{label}: {e}"));
        Ok(())
    };
    let Some(p) = o.audit.provider() else { return Ok(()) };
    if !crate::ai::configured(p) {
        return fail(ctx, crate::ai::not_configured(p), tr!("step.audit_no_key"));
    }
    let timed = o.audit_mode == AuditMode::SrtTimecodes;
    let chat = match crate::ai::get(p, None) {
        Ok(c) => c,
        Err(e) => return fail(ctx, e, tr!("step.audit_no_key")),
    };
    let id = ctx.job_id.clone();
    let cancelled = move || jobs::cancel_requested(&id);
    if o.audit_source == AuditSource::Video {
        match audit_from_video(ctx, p, timed, progress, &cancelled, &language) {
            Ok(md) => {
                write_text(&ctx.lesson_dir.join(a::AUDIT), &md)?;
                return Ok(());
            }
            Err(StepError::Cancelled) => return Err(StepError::Cancelled),
            Err(StepError::Failed(e)) if strict || ctx.segments.is_empty() => return fail(ctx, e, tr!("step.audit_video_failed")),
            Err(StepError::Failed(e)) => ctx.warn(tr!("step.audit_video_fallback", error = e)),
        }
    }
    if ctx.segments.is_empty() {
        ctx.warn(tr!("step.audit_empty_transcript"));
        return Ok(());
    }
    progress(0.0, &tr!("step.audit", provider = provider, model = chat.model()));
    let duration = (ctx.clean_duration > 0.0).then_some(ctx.clean_duration);
    match crate::ai::audit::write(chat.as_ref(), &transcripts::compact(&ctx.segments), duration, timed, progress, &cancelled, &language) {
        Ok(md) => {
            write_text(&ctx.lesson_dir.join(a::AUDIT), &md)?;
            Ok(())
        }
        Err(crate::ai::AiError::Cancelled) => Err(StepError::Cancelled),
        Err(_) if ctx.cancelled() => Err(StepError::Cancelled),
        Err(e) => fail(ctx, e.to_string(), tr!("step.audit_failed")),
    }
}

/// Gemini watches an optimized copy (rule 3) of the lesson's own video (already on the clean timeline), else of the
/// original recording, with the transcript of each part when there is one.
fn audit_from_video(ctx: &mut JobContext, p: crate::settings::Provider, timed: bool, progress: Progress, cancelled: &dyn Fn() -> bool, language: &str) -> StepResult<String> {
    if !crate::ai::info(p).can_watch_video {
        return Err(StepError::Failed(tr!("step.no_video_audit", provider = p.as_str())));
    }
    let own = ctx.lesson_dir.join(a::VIDEO);
    let source = if own.is_file() {
        Some(own)
    } else if ctx.original_kind == OriginalKind::Video && !ctx.original_file.is_empty() {
        Some(LessonFiles::original_of(&ctx.lesson_dir, &ctx.original_file)).filter(|p| p.is_file())
    } else {
        None
    };
    let source = source.ok_or_else(|| StepError::Failed(tr!("step.no_video_file")))?;
    progress(0.0, &tr!("step.video_proxy"));
    std::fs::create_dir_all(&ctx.work_dir)?;
    let proxy = media::analysis_proxy(&source, &ctx.work_dir.join("analysis.mp4"))?;
    let s = store::get();
    let gemini = crate::ai::providers::gemini::Gemini { key: crate::settings::api_key(&s, p), model: s.ai.gemini_model.clone() };
    let segments = ctx.segments.clone();
    let between = move |a: f64, b: f64| transcripts::compact(&segments.iter().filter(|s| a <= s.clean_start && s.clean_start < b).cloned().collect::<Vec<_>>());
    gemini.audit_from_video(&proxy, ctx.clean_duration, timed, &between, progress, cancelled, language).map_err(|e| match e {
        crate::ai::AiError::Cancelled => StepError::Cancelled,
        e => StepError::Failed(e.to_string()),
    })
}

fn save(ctx: &mut JobContext, progress: Progress) -> StepResult {
    progress(0.0, &tr!("step.save"));
    let o = &ctx.options;
    let mut lesson = ctx.lesson.clone().unwrap_or_else(|| Lesson {
        id: format!("less_{}", ctx.job_id),
        job_id: ctx.job_id.clone(),
        project_id: o.project_id.clone(),
        title: if o.lesson_title.trim().is_empty() { tr!("lesson.default_title", id = ctx.job_id) } else { o.lesson_title.trim().into() },
        notes: o.notes.clone(),
        status: if ctx.segments.is_empty() { LessonStatus::ToReview } else { LessonStatus::InProgress },
        ..Default::default()
    });
    if ctx.lesson.is_none() {
        lesson.orig_duration_sec = ctx.stats.orig_duration_sec;
        lesson.clean_duration_sec = ctx.stats.clean_duration_sec;
        lesson.saved_percent = ctx.stats.saved_percent;
        lesson.schema_version = SCHEMA_VERSION;
        lesson.cut_silence = o.pipeline.cut_silence;
        lesson.original_file = ctx.original_file.clone();
        lesson.original_kind = ctx.original_kind;
    }
    lesson.speech_language = ctx.speech_language.clone();
    lesson.audit_language = ctx.audit_language.clone();
    ctx.lesson = Some(Lessons::save(&lesson)?);
    Ok(())
}

fn run_step(kind: StepKind, ctx: &mut JobContext, progress: Progress) -> StepResult {
    // every FFmpeg a step starts is killed at once on a cancel
    let id = ctx.job_id.clone();
    let watch = media::Watch { cancelled: Arc::new(move || jobs::cancel_requested(&id)), progress: None };
    let result = media::watched(watch, || run_step_inner(kind, ctx, progress));
    match result {
        Err(StepError::Failed(_)) if ctx.cancelled() => Err(StepError::Cancelled),
        other => other,
    }
}

fn run_step_inner(kind: StepKind, ctx: &mut JobContext, progress: Progress) -> StepResult {
    match kind {
        StepKind::Extract => extract(ctx, progress),
        StepKind::Vad => detect(ctx, progress),
        StepKind::Audio => audio(ctx, progress),
        StepKind::Video => video(ctx, progress),
        StepKind::Transcribe { strict } => transcribe(ctx, progress, strict),
        StepKind::Audit { strict } => audit(ctx, progress, strict),
        StepKind::Save => save(ctx, progress),
    }
}

// ---------------------------------------------------------------- runner

pub fn planned_stages(steps: &[StepKind], o: &PipelineDefaults) -> Vec<Stage> {
    order(steps, o).iter().map(|s| s.stage()).collect()
}

fn publish(id: &str, stage: Stage, start: f64, weighted: f64, total: f64, message: &str) {
    let pct = ((start + weighted) / total * 100.0) as i64;
    jobs::update(id, |j| {
        j.status = Status::Processing;
        j.stage = stage;
        j.progress = pct.min(99);
        j.message = message.to_string();
    });
}

fn run(steps: &[StepKind], ctx: &mut JobContext) -> StepResult {
    let planned = order(steps, &ctx.options.pipeline);
    let total = planned.iter().map(|s| s.weight()).sum::<f64>().max(1.0);
    let mut done = 0.0;
    let mut i = 0;
    while i < planned.len() {
        ctx.check()?;
        let step = planned[i];
        if step == StepKind::Video && step.enabled(ctx) {
            // what follows and needs nothing from the video runs next to it, one step after another
            let side: Vec<StepKind> = planned[i + 1..].iter().copied().take_while(|s| s.beside_video(&ctx.options.pipeline)).collect();
            if !side.is_empty() {
                together(step, &side, ctx, done, total)?;
                done += step.weight() + side.iter().map(|s| s.weight()).sum::<f64>();
                i += 1 + side.len();
                continue;
            }
        }
        if step.enabled(ctx) {
            let id = ctx.job_id.clone();
            let (start, w, stage) = (done, step.weight(), step.stage());
            tracing::info!("[{id}] step {:?}", stage);
            let progress = move |f: f64, m: &str| publish(&id, stage, start, w * f.clamp(0.0, 1.0), total, m);
            progress(0.0, "");
            run_step(step, ctx, &progress)?;
        }
        done += step.weight();
        i += 1;
    }
    Ok(())
}

/// The video encode on one thread and the `side` steps (transcription, audit), one after another, on this one. The
/// video works on a copy of what it needs and hands its results back; the job shows the first unfinished step as
/// its stage and both lines in its message.
fn together(video_step: StepKind, side: &[StepKind], ctx: &mut JobContext, start: f64, total: f64) -> StepResult {
    tracing::info!("[{}] at once: video | {:?}", ctx.job_id, side.iter().map(|s| s.stage()).collect::<Vec<_>>());
    let id = ctx.job_id.clone();
    // [video fraction, side fraction (of all side steps)], each with its line; the side's current stage
    let state = Arc::new(Mutex::new(([(0.0f64, String::new()), (0.0f64, String::new())], side[0].stage())));
    let side_weight: f64 = side.iter().map(|s| s.weight()).sum();
    let weights = [video_step.weight(), side_weight];
    let show = {
        let state = state.clone();
        let id = id.clone();
        move || {
            let (s, side_stage) = &*state.lock().unwrap();
            let running: Vec<usize> = (0..2).filter(|k| s[*k].0 < 1.0).collect();
            let message = running.iter().map(|k| s[*k].1.clone()).filter(|m| !m.is_empty()).collect::<Vec<_>>().join(" · ");
            let stage = if s[0].0 < 1.0 { video_step.stage() } else { *side_stage };
            publish(&id, stage, start, weights[0] * s[0].0 + weights[1] * s[1].0, total, &message);
        }
    };
    let video_progress = {
        let (state, show) = (state.clone(), show.clone());
        move |f: f64, m: &str| {
            state.lock().unwrap().0[0] = (f.clamp(0.0, 0.999), m.to_string());
            show();
        }
    };
    // the video step reads only what earlier steps set; it gets its own context copy and its results are merged back
    let mut vctx = shallow_copy(ctx);
    let (video_result, other_result) = std::thread::scope(|scope| {
        let v = std::thread::Builder::new().stack_size(BIG_STACK).spawn_scoped(scope, || {
            let r = run_step(video_step, &mut vctx, &video_progress);
            state.lock().unwrap().0[0].0 = 1.0; // finished: the stage moves on to the side step
            show();
            r
        }).expect("video thread");
        let mut before = 0.0;
        let mut o: StepResult = Ok(());
        for step in side {
            if step.enabled(ctx) {
                tracing::info!("[{}] step {:?} (beside the video)", ctx.job_id, step.stage());
                state.lock().unwrap().1 = step.stage();
                let (w, b) = (step.weight(), before);
                let (st, sh) = (state.clone(), show.clone());
                let progress = move |f: f64, m: &str| {
                    st.lock().unwrap().0[1] = (((b + w * f.clamp(0.0, 1.0)) / side_weight).min(0.999), m.to_string());
                    sh();
                };
                o = run_step(*step, ctx, &progress);
                if o.is_err() {
                    break;
                }
            }
            before += step.weight();
        }
        if o.is_ok() {
            state.lock().unwrap().0[1] = (1.0, String::new());
            show();
        }
        (v.join().unwrap(), o)
    });
    ctx.stats.has_video = vctx.stats.has_video;
    ctx.stats.orig_video_size_mb = vctx.stats.orig_video_size_mb;
    ctx.stats.clean_video_size_mb = vctx.stats.clean_video_size_mb;
    ctx.stats.video_saved_percent = vctx.stats.video_saved_percent;
    ctx.stats.video_encoder = vctx.stats.video_encoder.clone();
    ctx.stats.av_drift_sec = vctx.stats.av_drift_sec;
    ctx.original_file = vctx.original_file.clone();
    ctx.original_kind = vctx.original_kind;
    ctx.is_uploaded = vctx.is_uploaded;
    ctx.warnings.append(&mut vctx.warnings);
    // a cancel first, then any failure
    for r in [&video_result, &other_result] {
        if matches!(r, Err(StepError::Cancelled)) {
            return Err(StepError::Cancelled);
        }
    }
    video_result.and(other_result)
}

fn shallow_copy(c: &JobContext) -> JobContext {
    JobContext {
        job_id: c.job_id.clone(),
        options: c.options.clone(),
        media_path: c.media_path.clone(),
        is_uploaded: c.is_uploaded,
        lesson: c.lesson.clone(),
        lesson_dir: c.lesson_dir.clone(),
        raw_wav: c.raw_wav.clone(),
        playback_wav: c.playback_wav.clone(),
        work_dir: c.work_dir.join("video"),
        fps: c.fps,
        orig_duration: c.orig_duration,
        clean_duration: c.clean_duration,
        spans: c.spans.clone(),
        time_map: c.time_map.clone(),
        segments: Vec::new(),
        stats: Stats::default(),
        warnings: Vec::new(),
        speech_language: c.speech_language.clone(),
        audit_language: c.audit_language.clone(),
        original_file: c.original_file.clone(),
        original_kind: c.original_kind,
    }
}

fn execute(steps: &'static [StepKind], mut ctx: JobContext) {
    let id = ctx.job_id.clone();
    media::LOW_PRIORITY.store(store::get().compute.quiet, std::sync::atomic::Ordering::Relaxed);
    let result = run(steps, &mut ctx);
    let warning = (!ctx.warnings.is_empty()).then(|| ctx.warnings.join("\n"));
    match result {
        Ok(()) => jobs::update(&id, |j| {
            j.status = Status::Completed;
            j.stage = Stage::Done;
            j.progress = 100;
            j.message = tr!("job.done");
            j.stats = Some(ctx.stats.clone());
            j.warning = warning;
            j.lesson_id = ctx.lesson.as_ref().map(|l| l.id.clone());
        }),
        Err(StepError::Cancelled) => jobs::update(&id, |j| {
            j.status = Status::Cancelled;
            j.message = tr!("job.cancelled");
        }),
        // a step that broke because of the cancel (a killed FFmpeg, a dropped request) is a cancel, not a failure
        Err(StepError::Failed(_)) if ctx.cancelled() => jobs::update(&id, |j| {
            j.status = Status::Cancelled;
            j.message = tr!("job.cancelled");
        }),
        Err(StepError::Failed(e)) => {
            tracing::error!("[{id}] failed: {e}");
            jobs::update(&id, |j| {
                j.status = Status::Error;
                j.error = Some(e);
                j.message = tr!("job.failed");
            })
        }
    }
    ctx.cleanup();
}

type Task = (&'static [StepKind], JobContext);

/// Threads that run whisper.cpp: its graph code needs more than the default 2 MB.
const BIG_STACK: usize = 64 << 20;

/// One worker thread: jobs run one at a time, in the order they were queued.
fn worker() -> &'static Mutex<Sender<Task>> {
    static W: OnceLock<Mutex<Sender<Task>>> = OnceLock::new();
    W.get_or_init(|| {
        let (tx, rx) = channel::<Task>();
        std::thread::Builder::new()
            .name("pipeline".into())
            .stack_size(BIG_STACK)
            .spawn(move || {
                for (steps, ctx) in rx {
                    if jobs::cancel_requested(&ctx.job_id) {
                        let id = ctx.job_id.clone();
                        ctx.cleanup();
                        jobs::update(&id, |j| {
                            j.status = Status::Cancelled;
                            j.message = tr!("job.cancelled");
                        });
                        continue;
                    }
                    execute(steps, ctx);
                }
            })
            .expect("pipeline thread");
        Mutex::new(tx)
    })
}

pub fn start_processing(options: JobOptions, media_path: PathBuf, is_uploaded: bool) -> Result<jobs::Job, String> {
    let title = if options.lesson_title.trim().is_empty() { tr!("job.new_lesson") } else { options.lesson_title.trim().to_string() };
    let job = jobs::create(Kind::Process, &title, planned_stages(&PROCESS, &options.pipeline)).map_err(|e| e.0)?;
    let ctx = JobContext::new(&job.id, options, Some(media_path), is_uploaded, None).map_err(|e| e.to_string())?;
    worker().lock().unwrap().send((&PROCESS, ctx)).map_err(|e| e.to_string())?;
    Ok(job)
}

/// Recognize speech of a saved lesson from its clean audio (media is not redone), then the audit if enabled.
pub fn start_transcription(lesson: Lesson, options: JobOptions) -> Result<jobs::Job, String> {
    let job = jobs::create(Kind::Process, &tr!("job.transcribe_title", title = lesson.title), planned_stages(&TRANSCRIBE, &options.pipeline)).map_err(|e| e.0)?;
    let mut ctx = JobContext::new(&job.id, options, None, false, Some(lesson)).map_err(|e| e.to_string())?;
    ctx.time_map = TimeMap::new(crate::fs::read_json(&ctx.lesson_dir.join(a::TIME_MAP)).unwrap_or_default());
    worker().lock().unwrap().send((&TRANSCRIBE, ctx)).map_err(|e| e.to_string())?;
    Ok(job)
}

pub fn start_audit(lesson: Lesson, options: JobOptions) -> Result<jobs::Job, String> {
    let job = jobs::create(Kind::Audit, &tr!("job.audit_title", title = lesson.title), planned_stages(&AUDIT, &options.pipeline)).map_err(|e| e.0)?;
    let mut ctx = JobContext::new(&job.id, options, None, false, Some(lesson)).map_err(|e| e.to_string())?;
    ctx.segments = transcripts::load(&ctx.lesson_dir);
    worker().lock().unwrap().send((&AUDIT, ctx)).map_err(|e| e.to_string())?;
    Ok(job)
}

pub fn lesson_dir_of(job_id: &str) -> PathBuf {
    store::paths().lesson_dir(job_id)
}
