//! FFmpeg: probing, audio extraction, the silence-cut clean MP3 and the jump-cut video. FFmpeg is the copy bundled
//! with the app (LECTURE_STUDIO_FFMPEG_DIR, set by the app to its resources), else the one on this computer.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;

use crate::timeline::{MapEntry, Span, TimeMap};
use crate::tr;

/// 16 kHz mono: what speech detection and Whisper read.
pub const SPEECH_RATE: u32 = 16_000;
/// The clean MP3 the player plays is cut from a 48 kHz copy: the 16 kHz one would sound like a phone line.
pub const PLAYBACK_RATE: u32 = 48_000;

/// Highpass 80 Hz + gentle compression + loudness normalisation for OBS voice tracks.
pub const ENHANCE_FILTER: &str = "highpass=f=80,acompressor=threshold=-21dB:ratio=3:attack=5:release=50,loudnorm=I=-16:TP=-1.5:LRA=11";

/// Quiet mode: FFmpeg yields the CPU to everything else (set per job by the pipeline).
pub static LOW_PRIORITY: AtomicBool = AtomicBool::new(false);

#[derive(Debug)]
pub enum MediaError {
    /// The input cannot be processed; the message is for the user.
    Input(String),
    Failed(String),
}

impl std::fmt::Display for MediaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Input(m) | Self::Failed(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for MediaError {}

pub type Result<T> = std::result::Result<T, MediaError>;

/// What a job thread's FFmpeg runs watch: its cancel (the process is killed at once) and, for a long encode, where
/// to report how much of the expected output is written (`expected_sec` of output = 1.0).
#[derive(Clone)]
pub struct Watch {
    pub cancelled: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
    pub progress: Option<(std::sync::Arc<std::sync::atomic::AtomicU64>, f64)>,
}

thread_local! {
    static WATCH: std::cell::RefCell<Option<Watch>> = const { std::cell::RefCell::new(None) };
}

/// Run `f` with every FFmpeg it starts on this thread watched.
pub fn watched<R>(w: Watch, f: impl FnOnce() -> R) -> R {
    let before = WATCH.with(|c| c.replace(Some(w)));
    let r = f();
    WATCH.with(|c| *c.borrow_mut() = before);
    r
}

/// The fraction a progress cell holds (stored as f64 bits).
pub fn fraction(cell: &std::sync::atomic::AtomicU64) -> f64 {
    f64::from_bits(cell.load(Ordering::Relaxed))
}

fn tool(name: &str) -> Option<PathBuf> {
    let exe = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    let mut dirs: Vec<PathBuf> = std::env::var_os("LECTURE_STUDIO_FFMPEG_DIR").map(PathBuf::from).into_iter().collect();
    dirs.extend(std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).unwrap_or_default());
    dirs.extend([PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin")]); // a .app has a short PATH
    dirs.into_iter().map(|d| d.join(&exe)).find(|p| p.is_file())
}

pub fn ffmpeg() -> Option<&'static PathBuf> {
    static P: OnceLock<Option<PathBuf>> = OnceLock::new();
    P.get_or_init(|| tool("ffmpeg")).as_ref()
}

pub fn ffprobe() -> Option<&'static PathBuf> {
    static P: OnceLock<Option<PathBuf>> = OnceLock::new();
    P.get_or_init(|| tool("ffprobe")).as_ref()
}

pub fn available() -> bool {
    ffmpeg().is_some() && ffprobe().is_some()
}

fn require(p: Option<&'static PathBuf>) -> Result<&'static PathBuf> {
    p.ok_or_else(|| MediaError::Failed(tr!("media.no_ffmpeg")))
}

fn command(exe: &Path) -> Command {
    let mut c = if LOW_PRIORITY.load(Ordering::Relaxed) && !cfg!(windows) {
        let mut n = Command::new("nice");
        n.args(["-n", "10"]).arg(exe);
        n
    } else {
        Command::new(exe)
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL: u32 = 0x0000_4000;
        let flags = if LOW_PRIORITY.load(Ordering::Relaxed) { CREATE_NO_WINDOW | BELOW_NORMAL } else { CREATE_NO_WINDOW };
        c.creation_flags(flags);
    }
    c.stdin(Stdio::null());
    c
}

/// Errors only on stderr (no banner, no stats): a failure message is the reason, not the tail of a progress log.
/// Watched (see `watched`): a cancel kills FFmpeg at once, and the encode's progress is read from `-progress`.
pub fn run_ffmpeg(args: &[String], what: &str) -> Result<()> {
    let exe = require(ffmpeg())?;
    let watch = WATCH.with(|c| c.borrow().clone());
    let mut cmd = command(exe);
    cmd.args(["-hide_banner", "-nostats", "-loglevel", "error"]);
    let progress = watch.as_ref().and_then(|w| w.progress.clone());
    if progress.is_some() {
        cmd.args(["-progress", "pipe:1"]);
    }
    let mut child = cmd
        .args(args)
        .stdout(if progress.is_some() { Stdio::piped() } else { Stdio::null() })
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| MediaError::Failed(e.to_string()))?;
    let stderr = child.stderr.take();
    let err_reader = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut e) = stderr {
            let _ = std::io::Read::read_to_string(&mut e, &mut text);
        }
        text
    });
    if let (Some((cell, expected)), Some(out)) = (progress, child.stdout.take()) {
        std::thread::spawn(move || {
            use std::io::BufRead;
            for line in std::io::BufReader::new(out).lines().map_while(std::result::Result::ok) {
                // out_time_us (out_time_ms is microseconds too, in older builds)
                if let Some(v) = line.strip_prefix("out_time_us=").or_else(|| line.strip_prefix("out_time_ms=")) {
                    if let (Ok(us), true) = (v.trim().parse::<f64>(), expected > 0.0) {
                        cell.store((us / 1e6 / expected).clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
                    }
                }
            }
        });
    }
    let status = loop {
        if let Some(st) = child.try_wait().map_err(|e| MediaError::Failed(e.to_string()))? {
            break st;
        }
        if watch.as_ref().is_some_and(|w| (w.cancelled)()) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(MediaError::Failed(tr!("job.cancelled")));
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    if status.success() {
        return Ok(());
    }
    let err = err_reader.join().unwrap_or_default();
    let lines: Vec<&str> = err.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(4)..].join(" | ");
    let detail: String = tail.chars().rev().take(500).collect::<Vec<_>>().into_iter().rev().collect();
    let detail = if detail.is_empty() { tr!("media.exit_code", code = status.code().unwrap_or(-1)) } else { detail };
    Err(MediaError::Failed(tr!("media.ffmpeg_failed", what = what, detail = detail)))
}

pub fn ffprobe_json(path: &Path, args: &[&str]) -> Result<Value> {
    let exe = require(ffprobe())?;
    let out = command(exe)
        .args(["-v", "error", "-of", "json"])
        .args(args)
        .arg(path)
        .output()
        .map_err(|e| MediaError::Failed(e.to_string()))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(MediaError::Failed(format!("ffprobe: {}", &err[err.len().saturating_sub(300)..])));
    }
    Ok(serde_json::from_slice(&out.stdout).unwrap_or(Value::Null))
}

pub fn probe_duration(path: &Path) -> Result<f64> {
    let d = ffprobe_json(path, &["-show_entries", "format=duration"])?;
    Ok(num(&d["format"]["duration"]))
}

fn num(v: &Value) -> f64 {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0.0)
}

/// Before a job starts: readable media with a sound track. Returns the duration. Common failure: a stream downloaded
/// from YouTube ("videoplayback") carries video only — its sound is a separate file.
pub fn check_input(path: &Path) -> Result<f64> {
    let d = ffprobe_json(path, &["-show_entries", "stream=codec_type:format=duration"]).map_err(|e| MediaError::Input(tr!("media.unreadable", error = e)))?;
    let kinds: Vec<&str> = d["streams"].as_array().map(|s| s.iter().filter_map(|x| x["codec_type"].as_str()).collect()).unwrap_or_default();
    if !kinds.contains(&"audio") {
        let hint = if kinds.contains(&"video") { tr!("media.youtube_hint") } else { String::new() };
        return Err(MediaError::Input(tr!("media.no_audio", hint = hint)));
    }
    Ok(num(&d["format"]["duration"]))
}

/// FPS of the first real video stream, or None (no video, or cover art only).
pub fn probe_video(path: &Path) -> Option<f64> {
    let d = ffprobe_json(path, &["-select_streams", "v:0", "-show_entries", "stream=codec_name,avg_frame_rate,r_frame_rate:stream_disposition=attached_pic"]).ok()?;
    let st = d["streams"].as_array()?.first()?;
    let art = ["mjpeg", "png", "bmp", "gif"].contains(&st["codec_name"].as_str().unwrap_or(""));
    if art || st["disposition"]["attached_pic"].as_i64() == Some(1) {
        return None;
    }
    ["avg_frame_rate", "r_frame_rate"].iter().find_map(|k| {
        let (n, d) = st[*k].as_str()?.split_once('/')?;
        let (n, d): (f64, f64) = (n.parse().ok()?, d.parse().ok()?);
        (n > 0.0 && d > 0.0).then(|| n / d)
    })
}

/// "" if the app window can play the file as is, else a short reason (container or codec).
pub fn browser_playback_problem(path: &Path) -> String {
    let d = match ffprobe_json(path, &["-show_entries", "format=format_name:stream=codec_type,codec_name"]) {
        Ok(d) => d,
        Err(e) => return e.to_string().chars().take(120).collect(),
    };
    const CONTAINERS: [&str; 6] = ["mov,mp4,m4a,3gp,3g2,mj2", "matroska,webm", "mp3", "ogg", "wav", "flac"];
    const VIDEO: [&str; 4] = ["h264", "vp8", "vp9", "av1"];
    const AUDIO: [&str; 8] = ["aac", "mp3", "opus", "vorbis", "flac", "pcm_s16le", "pcm_s24le", "pcm_f32le"];
    let container = d["format"]["format_name"].as_str().unwrap_or("");
    if !CONTAINERS.contains(&container) {
        return tr!("media.container", name = container);
    }
    for st in d["streams"].as_array().into_iter().flatten() {
        let codec = st["codec_name"].as_str().unwrap_or("");
        match st["codec_type"].as_str() {
            Some("video") if !VIDEO.contains(&codec) && codec != "mjpeg" && codec != "png" => return tr!("media.video_codec", name = codec),
            Some("audio") if !AUDIO.contains(&codec) => return tr!("media.audio_codec", name = codec),
            _ => {}
        }
    }
    String::new()
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Media -> mono PCM WAV at `rate`. Returns the duration in seconds.
pub fn extract_wav(input: &Path, wav: &Path, rate: u32, enhance: bool) -> Result<f64> {
    if let Some(d) = wav.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let mut args = vec!["-y".into(), "-i".into(), s(input), "-vn".into()];
    if enhance {
        args.extend(["-af".into(), ENHANCE_FILTER.into()]);
    }
    args.extend(["-acodec".into(), "pcm_s16le".into(), "-ar".into(), rate.to_string(), "-ac".into(), "1".into(), s(wav)]);
    run_ffmpeg(&args, "audio extraction")?;
    probe_duration(wav)
}

/// A compact mono MP3 (speech for a cloud model).
pub fn encode_mp3(src: &Path, dst: &Path, bitrate: &str) -> Result<PathBuf> {
    if let Some(d) = dst.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    run_ffmpeg(&["-y".into(), "-i".into(), s(src), "-vn".into(), "-ac".into(), "1".into(), "-c:a".into(), "libmp3lame".into(), "-b:a".into(), bitrate.into(), s(dst)], "speech mp3")?;
    Ok(dst.to_path_buf())
}

/// Spans of at least 40 ms, in order.
pub fn valid_spans(spans: &[Span]) -> Vec<Span> {
    spans.iter().copied().filter(|(a, b)| b - a >= 0.04).collect()
}

pub fn read_wav_mono(path: &Path) -> Result<(Vec<f32>, u32)> {
    let mut r = hound::WavReader::open(path).map_err(|e| MediaError::Failed(e.to_string()))?;
    let spec = r.spec();
    let ch = spec.channels.max(1) as usize;
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Int => {
            let scale = (1i64 << (spec.bits_per_sample - 1)) as f32;
            r.samples::<i32>().map(|x| x.map(|v| v as f32 / scale)).collect::<std::result::Result<_, _>>()
        }
        hound::SampleFormat::Float => r.samples::<f32>().collect::<std::result::Result<_, _>>(),
    }
    .map_err(|e| MediaError::Failed(e.to_string()))?;
    let mono = if ch == 1 { samples } else { samples.chunks(ch).map(|c| c.iter().sum::<f32>() / ch as f32).collect() };
    Ok((mono, spec.sample_rate))
}

/// The samples inside the spans, laid end to end with 5 ms equal-power fades at every cut, plus the spans actually kept
/// and their exact lengths (from the sample counts). Empty spans = the whole recording.
pub fn cut_samples(raw: &[f32], rate: u32, spans: &[Span]) -> (Vec<f32>, Vec<Span>, Vec<f64>) {
    let total = raw.len();
    let mut valid = valid_spans(spans);
    if valid.is_empty() {
        valid = vec![(0.0, total as f64 / rate as f64)];
    }
    let fade = (rate as f64 * 0.005) as usize;
    let mut clean: Vec<f32> = Vec::with_capacity(total);
    let (mut kept, mut lengths) = (Vec::new(), Vec::new());
    for (s, e) in valid {
        let a = ((s * rate as f64).round() as usize).min(total);
        let b = ((e * rate as f64).round() as usize).min(total);
        if b <= a {
            continue;
        }
        let start = clean.len();
        clean.extend_from_slice(&raw[a..b]);
        let chunk = &mut clean[start..];
        if fade > 0 && chunk.len() >= 2 * fade {
            let n = chunk.len();
            for i in 0..fade {
                let x = std::f64::consts::FRAC_PI_2 * i as f64 / (fade - 1).max(1) as f64;
                chunk[i] *= x.sin() as f32;
                chunk[n - fade + i] *= x.cos() as f32;
            }
        }
        kept.push((a as f64 / rate as f64, b as f64 / rate as f64));
        lengths.push((b - a) as f64 / rate as f64);
    }
    (clean, kept, lengths)
}

pub fn write_wav_mono(path: &Path, samples: &[f32], rate: u32) -> Result<()> {
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let spec = hound::WavSpec { channels: 1, sample_rate: rate, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut w = hound::WavWriter::create(path, spec).map_err(|e| MediaError::Failed(e.to_string()))?;
    for x in samples {
        w.write_sample((x.clamp(-1.0, 1.0) * i16::MAX as f32) as i16).map_err(|e| MediaError::Failed(e.to_string()))?;
    }
    w.finalize().map_err(|e| MediaError::Failed(e.to_string()))
}

/// The speech for Whisper on the clean timeline: the 16 kHz recording cut by the same spans.
pub fn clean_speech_wav(raw16: &Path, spans: &[Span], out: &Path) -> Result<()> {
    let (raw, rate) = read_wav_mono(raw16)?;
    let (clean, _, _) = cut_samples(&raw, rate, spans);
    write_wav_mono(out, &clean, rate)
}

pub struct CleanAudio {
    pub orig_duration_sec: f64,
    pub clean_duration_sec: f64,
    pub time_map: Vec<MapEntry>,
}

/// The clean MP3: the spans sliced out of a WAV, 5 ms equal-power fades at every cut, encoded at 128 kbps. The time
/// map comes from the exact sample counts written.
pub fn clean_audio(wav: &Path, output: &Path, spans: &[Span], tmp_dir: &Path) -> Result<CleanAudio> {
    let (raw, rate) = read_wav_mono(wav)?;
    let orig = raw.len() as f64 / rate as f64;
    let (clean, kept, lengths) = cut_samples(&raw, rate, spans);
    let tmp = tmp_dir.join(format!("clean-{}.wav", uuid::Uuid::new_v4().simple()));
    write_wav_mono(&tmp, &clean, rate)?;
    let encoded = run_ffmpeg(&["-y".into(), "-i".into(), s(&tmp), "-c:a".into(), "libmp3lame".into(), "-b:a".into(), "128k".into(), s(output)], "MP3 encoding");
    let _ = std::fs::remove_file(&tmp);
    encoded?;
    let round3 = |x: f64| (x * 1000.0).round() / 1000.0;
    Ok(CleanAudio {
        orig_duration_sec: round3(orig),
        clean_duration_sec: round3(clean.len() as f64 / rate as f64),
        time_map: TimeMap::build(&kept, Some(&lengths)),
    })
}

/// A light copy for a cloud model to watch: 480p, 1 frame per second (what Gemini samples anyway), quiet mono speech.
pub fn analysis_proxy(src: &Path, dst: &Path) -> Result<PathBuf> {
    let args: Vec<String> = ["-y", "-i", &s(src), "-vf", "fps=1,scale=-2:'min(480,ih)'", "-c:v", "libx264", "-crf", "30", "-preset", "veryfast",
        "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "32k", "-ac", "1", "-movflags", "+faststart", &s(dst)]
        .iter()
        .map(|x| x.to_string())
        .collect();
    run_ffmpeg(&args, "video for analysis")?;
    Ok(dst.to_path_buf())
}

/// "Inside any span" as one FFmpeg expression: half-open intervals (a frame on a boundary belongs to one span only),
/// summed as a balanced tree — the expression parser fails on a flat chain of hundreds of terms.
pub fn select_expr(spans: &[Span]) -> String {
    fn tree(terms: &[String]) -> String {
        match terms.len() {
            0 => "0".into(),
            1 => terms[0].clone(),
            n => format!("({}+{})", tree(&terms[..n / 2]), tree(&terms[n / 2..])),
        }
    }
    let terms: Vec<String> = spans.iter().map(|(a, b)| format!("gte(t\\,{a:.6})*lt(t\\,{b:.6})")).collect();
    tree(&terms)
}

pub fn has_encoder(name: &str) -> bool {
    let Some(exe) = ffmpeg() else { return false };
    let Ok(out) = command(exe).args(["-hide_banner", "-encoders"]).output() else { return false };
    String::from_utf8_lossy(&out.stdout).lines().any(|l| l.split_whitespace().nth(1) == Some(name))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoder {
    X264,
    Nvenc,
}

impl Encoder {
    pub fn name(self) -> &'static str {
        match self {
            Self::X264 => "x264",
            Self::Nvenc => "nvenc",
        }
    }
}

/// NVENC when recognition runs on CUDA and this FFmpeg has it; x264 otherwise. The Apple encoder (VideoToolbox) is
/// not used: measured on an M-series Mac it was not faster than x264 and gave 6-9x larger files on screen recordings.
pub fn pick_encoder(cuda: bool) -> Encoder {
    if cuda && has_encoder("h264_nvenc") { Encoder::Nvenc } else { Encoder::X264 }
}

pub struct VideoJob {
    pub crf: i64,
    pub resolution: crate::settings::VideoResolution,
    pub encoder: Encoder,
    /// x264 threads; 0 = FFmpeg decides (every core).
    pub threads: usize,
    /// The input's frame rate (the spans are snapped to it); None = keep the timestamps as they are.
    pub fps: Option<f64>,
}

pub struct VideoResult {
    pub orig_size_mb: f64,
    pub clean_size_mb: f64,
    pub saved_percent: f64,
    pub duration_sec: f64,
    pub encoder: Encoder,
}

fn size_mb(p: &Path) -> f64 {
    let b = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0) as f64;
    (b / 1024.0 / 1024.0 * 100.0).round() / 100.0
}

impl VideoJob {
    fn encode_args(&self, encoder: Encoder) -> Vec<String> {
        let common = ["-pix_fmt", "yuv420p", "-movflags", "+faststart", "-c:a", "aac", "-b:a", "128k"];
        let mut a: Vec<String> = match encoder {
            // constant quality (cq ~ the CRF number), no bitrate cap; AQ spends bits on fine detail such as code text
            Encoder::Nvenc => ["-c:v", "h264_nvenc", "-preset", "p5", "-tune", "hq", "-rc", "vbr", "-cq", &self.crf.to_string(), "-b:v", "0", "-spatial-aq", "1", "-temporal-aq", "1"]
                .iter()
                .map(|x| x.to_string())
                .collect(),
            Encoder::X264 => {
                let mut v: Vec<String> = ["-c:v", "libx264", "-crf", &self.crf.to_string(), "-preset", "fast"].iter().map(|x| x.to_string()).collect();
                if self.threads > 0 {
                    v.extend(["-threads".into(), self.threads.to_string()]);
                }
                v
            }
        };
        a.extend(common.iter().map(|x| x.to_string()));
        a
    }

    fn scale(&self) -> Option<&'static str> {
        match self.resolution {
            crate::settings::VideoResolution::P1080 => Some("scale='min(1920,iw)':-2"),
            crate::settings::VideoResolution::P720 => Some("scale='min(1280,iw)':-2"),
            crate::settings::VideoResolution::Original => None,
        }
    }

    /// The same spans as the audio, cut and compressed with H.264 (+faststart for instant seeking). An NVENC failure
    /// re-encodes with x264. Empty spans = the whole video, re-encoded.
    pub fn process(&self, input: &Path, output: &Path, spans: &[Span], tmp_dir: &Path) -> Result<VideoResult> {
        match self.process_with(input, output, spans, tmp_dir, self.encoder) {
            Err(e) if self.encoder == Encoder::Nvenc => {
                tracing::warn!("NVENC failed, re-encoding with x264: {e}");
                self.process_with(input, output, spans, tmp_dir, Encoder::X264)
            }
            other => other,
        }
    }

    fn process_with(&self, input: &Path, output: &Path, spans: &[Span], tmp_dir: &Path, encoder: Encoder) -> Result<VideoResult> {
        let valid = valid_spans(spans);
        let mut args: Vec<String> = vec!["-y".into(), "-i".into(), s(input)];
        if valid.is_empty() {
            if let Some(sc) = self.scale() {
                args.extend(["-vf".into(), sc.into()]);
            }
            args.extend(self.encode_args(encoder));
            args.push(s(output));
            run_ffmpeg(&args, "video compression")?;
            return self.result(input, output, encoder);
        }
        // One pass: keep the frames and samples inside the spans (docs/BUGS.md B1: a trim branch per span took hours).
        // fps makes the frame rate constant first, so N/FRAME_RATE is the true time of a kept frame.
        let keep = select_expr(&valid);
        let fps = self.fps.filter(|f| *f > 0.0).map(|f| format!("fps={f:.6},")).unwrap_or_default();
        let graph = format!(
            "[0:v]{fps}select={keep},setpts=N/FRAME_RATE/TB,{}[outv];\n[0:a]aselect={keep},asetpts=N/SR/TB,aformat=channel_layouts=mono|stereo[outa]",
            self.scale().unwrap_or("null")
        );
        // A file, not the command line: hundreds of spans exceed Windows' 32 767 characters (docs/BUGS.md B2)
        let _ = std::fs::create_dir_all(tmp_dir);
        let script = tmp_dir.join(format!("cut-{}.txt", uuid::Uuid::new_v4().simple()));
        std::fs::write(&script, graph).map_err(|e| MediaError::Failed(e.to_string()))?;
        args.extend(["-/filter_complex".into(), s(&script), "-map".into(), "[outv]".into(), "-map".into(), "[outa]".into()]);
        tracing::info!("jump-cut: {} spans, {}, crf {}", valid.len(), encoder.name(), self.crf);
        args.extend(self.encode_args(encoder));
        args.push(s(output));
        let r = run_ffmpeg(&args, "video jump-cut");
        let _ = std::fs::remove_file(&script);
        r?;
        self.result(input, output, encoder)
    }

    fn result(&self, input: &Path, output: &Path, encoder: Encoder) -> Result<VideoResult> {
        let (orig, clean) = (size_mb(input), size_mb(output));
        Ok(VideoResult {
            orig_size_mb: orig,
            clean_size_mb: clean,
            saved_percent: if orig > 0.0 { ((orig - clean) / orig * 1000.0).round() / 10.0 } else { 0.0 },
            duration_sec: probe_duration(output)?,
            encoder,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_is_a_balanced_tree() {
        assert_eq!(select_expr(&[]), "0");
        assert_eq!(select_expr(&[(1.0, 2.0)]), "gte(t\\,1.000000)*lt(t\\,2.000000)");
        let e = select_expr(&(0..600).map(|i| (i as f64, i as f64 + 0.5)).collect::<Vec<_>>());
        let depth = e.chars().scan(0i32, |d, c| { *d += (c == '(') as i32 - (c == ')') as i32; Some(*d) }).max().unwrap();
        assert!(depth < 30, "depth {depth}");
    }
}
