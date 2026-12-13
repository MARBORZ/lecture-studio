//! Speech models on disk: Whisper (ggml) and Silero VAD, downloaded once into <app home>/models from the whisper.cpp
//! model repository. A download resumes after a dropped connection and lands under its real name only when complete.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::PathBuf;

use crate::config;

const BASE: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main";
const SILERO: (&str, &str) = ("ggml-silero-v5.1.2.bin", "https://huggingface.co/ggml-org/whisper-vad/resolve/main/ggml-silero-v5.1.2.bin");

pub fn dir() -> PathBuf {
    config::app_home().join("models")
}

/// The ggml file of a Whisper size from settings ("large-v3-turbo", "large-v3", "medium", "small"). The turbo model is
/// taken quantized (q5_0): measured on a lecture, 96% the same words as f16, ~20% faster on Metal, and a 550 MB
/// download instead of 1.6 GB. "large-v3-turbo-f16" asks for the full one.
pub fn whisper_file(size: &str) -> String {
    match size {
        "large-v3-turbo" => return "ggml-large-v3-turbo-q5_0.bin".into(),
        "large-v3-turbo-f16" => return "ggml-large-v3-turbo.bin".into(),
        _ => {}
    }
    let known = ["large-v3-turbo", "large-v3-turbo-q5_0", "large-v3-turbo-q8_0", "large-v3", "large-v3-q5_0", "medium", "medium-q5_0", "small", "base", "tiny"];
    let size = if known.contains(&size) { size } else { "large-v3-turbo" };
    format!("ggml-{size}.bin")
}

pub fn whisper_path(size: &str) -> PathBuf {
    dir().join(whisper_file(size))
}

pub fn silero_path() -> PathBuf {
    dir().join(SILERO.0)
}

pub fn is_ready(path: &std::path::Path) -> bool {
    path.is_file()
}

/// Download `url` to `dest` (resuming a `.part` left by an earlier try). `progress(done, total)`; `cancelled()` stops it.
pub fn download(url: &str, dest: &std::path::Path, progress: &dyn Fn(u64, u64), cancelled: &dyn Fn() -> bool) -> anyhow::Result<()> {
    if dest.is_file() {
        return Ok(());
    }
    std::fs::create_dir_all(dest.parent().unwrap())?;
    let part = dest.with_extension("part");
    let have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    let client = reqwest::blocking::Client::builder().timeout(None).connect_timeout(std::time::Duration::from_secs(20)).build()?;
    let mut req = client.get(url);
    if have > 0 {
        req = req.header("Range", format!("bytes={have}-"));
    }
    let mut resp = req.send()?.error_for_status()?;
    let resumed = resp.status() == reqwest::StatusCode::PARTIAL_CONTENT;
    let start = if resumed { have } else { 0 };
    let total = start + resp.content_length().unwrap_or(0);
    let mut file = OpenOptions::new().create(true).write(true).append(resumed).truncate(!resumed).open(&part)?;
    let mut done = start;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        if cancelled() {
            anyhow::bail!("cancelled");
        }
        let n = resp.read(&mut buf)?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        done += n as u64;
        progress(done, total);
    }
    file.flush()?;
    if total > 0 && done < total {
        anyhow::bail!("download incomplete: {done} of {total} bytes");
    }
    std::fs::rename(&part, dest)?;
    Ok(())
}

pub fn ensure_whisper(size: &str, progress: &dyn Fn(u64, u64), cancelled: &dyn Fn() -> bool) -> anyhow::Result<PathBuf> {
    let path = whisper_path(size);
    download(&format!("{BASE}/{}", whisper_file(size)), &path, progress, cancelled)?;
    Ok(path)
}

pub fn ensure_silero(progress: &dyn Fn(u64, u64), cancelled: &dyn Fn() -> bool) -> anyhow::Result<PathBuf> {
    let path = silero_path();
    download(SILERO.1, &path, progress, cancelled)?;
    Ok(path)
}
