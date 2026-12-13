//! Silero VAD speech detection (whisper.cpp's implementation of the same model and algorithm the Python app used):
//! speech spans in seconds from a 16 kHz mono WAV.

use std::path::Path;

use whisper_rs::{WhisperVadContext, WhisperVadContextParams, WhisperVadParams};

use crate::media::{self, SPEECH_RATE};
use crate::timeline::Span;
use crate::tr;

pub struct VadOptions {
    pub threshold: f32,
    pub min_silence_ms: i32,
    pub speech_pad_ms: i32,
    pub threads: i32,
}

pub fn detect_speech(wav: &Path, model: &Path, o: &VadOptions) -> anyhow::Result<Vec<Span>> {
    let (samples, rate) = media::read_wav_mono(wav)?;
    if rate != SPEECH_RATE {
        anyhow::bail!(tr!("media.vad_rate", expected = SPEECH_RATE, got = rate));
    }
    let mut ctx_params = WhisperVadContextParams::new();
    ctx_params.set_n_threads(o.threads.max(1));
    ctx_params.set_use_gpu(false); // a small model: the CPU is faster than a GPU round trip
    let mut ctx = WhisperVadContext::new(&model.to_string_lossy(), ctx_params).map_err(|e| anyhow::anyhow!("VAD model: {e:?}"))?;
    let mut p = WhisperVadParams::new();
    p.set_threshold(o.threshold);
    p.set_min_silence_duration(o.min_silence_ms);
    p.set_speech_pad(o.speech_pad_ms);
    p.set_min_speech_duration(250);
    let segments = ctx.segments_from_samples(p, &samples).map_err(|e| anyhow::anyhow!("VAD: {e:?}"))?;
    let duration = samples.len() as f64 / SPEECH_RATE as f64;
    // timestamps are centiseconds
    Ok(segments.map(|s| ((s.start as f64 / 100.0).max(0.0), (s.end as f64 / 100.0).min(duration))).filter(|(a, b)| b > a).collect())
}
