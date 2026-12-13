//! The Videos tab: search YouTube, show one video, download it for the Studio. Everything runs through yt-dlp on
//! this computer, in a child process: the app's own copy (<app home>/bin, installed and updated from yt-dlp's GitHub
//! releases by "Update"), else one on PATH or from Homebrew. No Google keys: search is yt-dlp's "ytsearch".
//! A download is a job of its own (kind "download") on a worker of its own (network, not CPU).

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc::{Sender, channel};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{Value, json};

use crate::fs::{read_json, write_json};
use crate::jobs::{self, Kind, Stage, Status};
use crate::settings::store;
use crate::{config, media, proc, tr};

const SEARCH_RESULTS: u32 = 20;
const MAX_PAGES: u32 = 10;
const MEDIA_EXT: [&str; 6] = ["mp4", "m4a", "webm", "mkv", "mov", "mp3"];
const FORMAT: &str = "bv*[height<=1080][ext=mp4][vcodec^=avc1]+ba[ext=m4a]/bv*[height<=1080][ext=mp4]+ba[ext=m4a]/b[height<=1080][ext=mp4]/bv*[height<=1080]+ba/b[height<=1080]/b";
const HOSTS: [&str; 8] = ["youtube.com", "www.youtube.com", "m.youtube.com", "music.youtube.com", "youtu.be", "www.youtu.be", "youtube-nocookie.com", "www.youtube-nocookie.com"];

static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{11}$").unwrap());
static PROGRESS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^LSPROGRESS\s+(\S+)%\s*(\S*)").unwrap());

fn own_bin() -> PathBuf {
    config::app_home().join("bin").join(if cfg!(windows) { "yt-dlp.exe" } else { "yt-dlp" })
}

/// The yt-dlp to run: the app's own copy first, then PATH and the usual install places.
pub fn ytdlp() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("LECTURE_STUDIO_YTDLP") {
        return Some(PathBuf::from(p));
    }
    let own = own_bin();
    if own.is_file() {
        return Some(own);
    }
    let name = if cfg!(windows) { "yt-dlp.exe" } else { "yt-dlp" };
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    dirs.extend([PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin")]);
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file())
}

fn cmd(args: &[&str]) -> Result<std::process::Command, String> {
    let exe = ytdlp().ok_or_else(|| tr!("video.no_downloader", error = "yt-dlp"))?;
    let mut c = proc::command(exe);
    c.args(["--no-warnings", "--ignore-config"]);
    if let Some(dir) = media::ffmpeg().and_then(|f| f.parent()) {
        c.arg("--ffmpeg-location").arg(dir);
    }
    c.args(args);
    Ok(c)
}

/// yt-dlp's error as something the user can act on.
fn explain(stderr: &str) -> String {
    let s = stderr.to_lowercase();
    let has = |w: &[&str]| w.iter().any(|x| s.contains(x));
    if has(&["confirm your age", "age-restricted", "inappropriate for some users"]) {
        return tr!("video.age");
    }
    if s.contains("not a bot") {
        return tr!("video.bot");
    }
    if has(&["private video", "video unavailable", "has been removed", "not available"]) {
        return tr!("video.unavailable");
    }
    if has(&["live event will begin", "premieres in", "is live"]) {
        return tr!("video.live");
    }
    if has(&["getaddrinfo", "name or service not known", "nodename nor servname", "network is unreachable", "timed out", "connection refused", "connection reset", "unable to download webpage", "failed to resolve"]) {
        return tr!("video.offline");
    }
    if has(&["unsupported url", "is not a valid url"]) {
        return tr!("video.bad_url");
    }
    let last = stderr.trim().lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("");
    tr!("video.failed", error = last.trim_start_matches("ERROR: ").chars().take(240).collect::<String>())
}

fn run(args: &[&str], timeout: Duration) -> Result<String, String> {
    let mut c = cmd(args)?;
    let child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(Stdio::null()).spawn().map_err(|e| tr!("video.no_downloader", error = e))?;
    let pid = child.id();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    match rx.recv_timeout(timeout) {
        Ok(Ok(out)) if out.status.success() => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
        Ok(Ok(out)) => {
            let err = String::from_utf8_lossy(&out.stderr).into_owned();
            tracing::warn!("yt-dlp {} failed: {}", args.first().unwrap_or(&""), err.chars().rev().take(500).collect::<String>().chars().rev().collect::<String>());
            Err(explain(&err))
        }
        Ok(Err(e)) => Err(tr!("video.no_downloader", error = e)),
        Err(_) => {
            proc::kill(pid);
            Err(tr!("video.offline"))
        }
    }
}

// ---------------------------------------------------------------- urls

/// The 11-character id of a YouTube link (watch, youtu.be, shorts, embed, live), or None.
pub fn video_id(url: &str) -> Option<String> {
    let raw = url.trim();
    if ID.is_match(raw) {
        return Some(raw.into());
    }
    let full = if raw.contains("://") { raw.to_string() } else { format!("https://{raw}") };
    let parsed = reqwest::Url::parse(&full).ok()?;
    let host = parsed.host_str()?;
    if !HOSTS.contains(&host) {
        return None;
    }
    let candidate = if host.ends_with("youtu.be") {
        parsed.path().trim_matches('/').split('/').next().unwrap_or("").to_string()
    } else if parsed.path() == "/watch" {
        parsed.query_pairs().find(|(k, _)| k == "v").map(|(_, v)| v.into_owned()).unwrap_or_default()
    } else {
        let parts: Vec<&str> = parsed.path().trim_matches('/').split('/').collect();
        if parts.len() > 1 && ["shorts", "embed", "live", "v"].contains(&parts[0]) { parts[1].to_string() } else { String::new() }
    };
    ID.is_match(&candidate).then_some(candidate)
}

fn watch_url(id: &str) -> String {
    format!("https://www.youtube.com/watch?v={id}")
}

fn thumbnail(id: &str) -> String {
    format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg")
}

fn item(e: &Value) -> Option<Value> {
    let id = e["id"].as_str().filter(|i| ID.is_match(i))?;
    if e.get("ie_key").and_then(|k| k.as_str()).is_some_and(|k| k != "Youtube") {
        return None; // channels and playlists in the results
    }
    Some(json!({
        "id": id, "url": watch_url(id), "title": e["title"].as_str().unwrap_or(id),
        "channel": e["channel"].as_str().or(e["uploader"].as_str()).unwrap_or(""),
        "duration": e["duration"].as_f64(), "views": e["view_count"].as_i64(), "thumbnail": thumbnail(id),
    }))
}

/// One page of results: page 2 asks YouTube for 40 and keeps items 21–40.
pub fn search(query: &str, page: u32) -> Result<Vec<Value>, String> {
    let q: String = query.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect();
    if q.is_empty() {
        return Ok(vec![]);
    }
    let page = page.clamp(1, MAX_PAGES);
    let (start, end) = ((page - 1) * SEARCH_RESULTS + 1, page * SEARCH_RESULTS);
    let out = run(&[&format!("ytsearch{end}:{q}"), "--flat-playlist", "--playlist-items", &format!("{start}-{end}"), "-J"], Duration::from_secs(40))?;
    let data: Value = serde_json::from_str(&out).unwrap_or(Value::Null);
    Ok(data["entries"].as_array().into_iter().flatten().filter_map(item).collect())
}

pub fn info(url: &str) -> Result<Value, String> {
    let id = video_id(url).ok_or_else(|| tr!("video.bad_url"))?;
    let out = run(&["-J", "--skip-download", "--no-playlist", &watch_url(&id)], Duration::from_secs(40))?;
    let e: Value = serde_json::from_str(&out).map_err(|e| tr!("video.failed", error = e))?;
    let mut v = item(&e).ok_or_else(|| tr!("video.bad_url"))?;
    let d = e["upload_date"].as_str().unwrap_or("");
    let description: String = e["description"].as_str().unwrap_or("").lines().take(6).collect::<Vec<_>>().join("\n").chars().take(600).collect();
    let o = v.as_object_mut().unwrap();
    o.insert("upload_date".into(), json!(if d.len() == 8 { format!("{}-{}-{}", &d[..4], &d[4..6], &d[6..8]) } else { String::new() }));
    o.insert("license".into(), json!(e["license"].as_str().unwrap_or("")));
    o.insert("description".into(), json!(description));
    o.insert("age_limit".into(), json!(e["age_limit"].as_i64().unwrap_or(0)));
    o.insert("is_live".into(), json!(e["is_live"].as_bool().unwrap_or(false)));
    Ok(v)
}

// ---------------------------------------------------------------- download

type Task = (String, String, String);

fn worker() -> &'static Mutex<Sender<Task>> {
    static W: OnceLock<Mutex<Sender<Task>>> = OnceLock::new();
    W.get_or_init(|| {
        let (tx, rx) = channel::<Task>();
        std::thread::Builder::new()
            .name("download".into())
            .spawn(move || {
                for (job_id, vid, title) in rx {
                    download(&job_id, &vid, &title);
                }
            })
            .expect("download thread");
        Mutex::new(tx)
    })
}

pub fn start_download(url: &str, title: &str) -> Result<jobs::Job, String> {
    let vid = video_id(url).ok_or_else(|| tr!("video.bad_url"))?;
    let title = title.trim().to_string();
    let job = jobs::create(Kind::Download, &if title.is_empty() { tr!("video.job_title", id = vid) } else { title.clone() }, vec![Stage::Download]).map_err(|e| e.0)?;
    worker().lock().unwrap().send((job.id.clone(), vid, title)).map_err(|e| e.to_string())?;
    Ok(job)
}

fn download(job_id: &str, vid: &str, title: &str) {
    let target = store::paths().downloads();
    let _ = std::fs::create_dir_all(&target);
    if jobs::cancel_requested(job_id) {
        jobs::update(job_id, |j| {
            j.status = Status::Cancelled;
            j.message = tr!("job.cancelled");
        });
        return;
    }
    jobs::update(job_id, |j| {
        j.status = Status::Processing;
        j.stage = Stage::Download;
        j.progress = 0;
        j.message = tr!("video.starting");
    });
    match run_download(vid, &target, job_id) {
        Ok(path) => {
            let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let name = if title.is_empty() { stem.rsplit_once(" [").map(|(a, _)| a.to_string()).unwrap_or(stem) } else { title.to_string() };
            jobs::update(job_id, |j| {
                j.status = Status::Completed;
                j.stage = Stage::Done;
                j.progress = 100;
                j.message = tr!("video.downloaded");
                j.media_path = Some(path.to_string_lossy().into_owned());
                j.title = name;
            });
        }
        Err(None) => {
            remove_partial(&target, vid);
            jobs::update(job_id, |j| {
                j.status = Status::Cancelled;
                j.message = tr!("job.cancelled");
            });
        }
        Err(Some(e)) => {
            remove_partial(&target, vid);
            tracing::error!("[{job_id}] download {vid} failed: {e}");
            jobs::update(job_id, |j| {
                j.status = Status::Error;
                j.error = Some(e);
                j.message = tr!("job.failed");
            });
        }
    }
}

/// yt-dlp in a child process; its lines move the job's progress, a cancel stops it. Err(None) = cancelled.
fn run_download(vid: &str, target: &Path, job_id: &str) -> Result<PathBuf, Option<String>> {
    let out = target.join("%(title).80B [%(id)s].%(ext)s");
    let mut c = cmd(&[
        "-f", FORMAT, "--merge-output-format", "mp4", "--no-playlist", "--no-mtime", "--windows-filenames", "--progress", "--newline",
        "--progress-template", "download:LSPROGRESS %(progress._percent_str)s %(info.vcodec)s",
        "--print", "after_move:LSFILE %(filepath)s", "-o", &out.to_string_lossy(), &watch_url(vid),
    ])
    .map_err(Some)?;
    let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(Stdio::null()).spawn().map_err(|e| Some(tr!("video.no_downloader", error = e)))?;
    let pid = child.id();
    let stderr = child.stderr.take().unwrap();
    let err_reader = std::thread::spawn(move || BufReader::new(stderr).lines().map_while(Result::ok).collect::<Vec<_>>());
    let (tx, rx) = channel::<String>();
    let stdout = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let (mut saved, mut shown) = (String::new(), 0i64);
    let mut started = [false, false];
    loop {
        if jobs::cancel_requested(job_id) {
            proc::kill(pid);
            let _ = child.wait();
            return Err(None);
        }
        let line = match rx.recv_timeout(Duration::from_millis(300)) {
            Ok(l) => l,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => break,
        };
        if let Some(m) = PROGRESS.captures(&line) {
            let Ok(pct) = m[1].parse::<f64>() else { continue };
            let sound = &m[2] == "none"; // the separate audio stream comes after the video one
            let first = !started[sound as usize];
            started[sound as usize] = true;
            if first && pct >= 100.0 {
                continue; // a fragmented stream opens with a bogus "100%"
            }
            let overall = if sound { 80.0 + pct * 0.15 } else { pct * 0.8 }.min(95.0);
            shown = shown.max(overall as i64); // the bar never goes back
            let label = if sound { tr!("video.progress_audio", pct = pct as i64) } else { tr!("video.progress_video", pct = pct as i64) };
            jobs::update(job_id, |j| {
                j.progress = shown;
                j.message = label;
            });
        } else if let Some(f) = line.strip_prefix("LSFILE ") {
            saved = f.trim().to_string();
            jobs::update(job_id, |j| {
                j.progress = 99;
                j.message = tr!("video.merging");
            });
        }
    }
    let status = child.wait();
    if jobs::cancel_requested(job_id) {
        return Err(None);
    }
    let err = err_reader.join().unwrap_or_default().join("\n");
    if !status.is_ok_and(|s| s.success()) || saved.is_empty() {
        return Err(Some(explain(&err)));
    }
    Ok(PathBuf::from(saved))
}

/// What a stopped download leaves: .part, .ytdl and the separate streams before merging. A finished file stays.
fn remove_partial(target: &Path, vid: &str) {
    static STREAM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.f\d+\.\w+(\.part)?$").unwrap());
    let Ok(entries) = std::fs::read_dir(target) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.contains(&format!("[{vid}]")) && (name.ends_with(".part") || name.ends_with(".ytdl") || name.ends_with(".temp") || STREAM.is_match(&name)) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

// ---------------------------------------------------------------- the downloader itself

static LATEST: Mutex<Option<(Instant, String)>> = Mutex::new(None);

fn vkey(v: &str) -> Vec<u64> {
    Regex::new(r"\d+").unwrap().find_iter(v).filter_map(|m| m.as_str().parse().ok()).collect()
}

/// The newest yt-dlp release (an hour's cache); "" when offline.
fn latest() -> String {
    if let Some((at, v)) = LATEST.lock().unwrap().as_ref()
        && at.elapsed() < Duration::from_secs(3600) && !v.is_empty() {
            return v.clone();
        }
    let v = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
        .ok()
        .and_then(|c| c.get("https://pypi.org/pypi/yt-dlp/json").header("User-Agent", "lecture-studio").send().ok())
        .and_then(|r| r.json::<Value>().ok())
        .and_then(|v| v["info"]["version"].as_str().map(String::from))
        .unwrap_or_default();
    if !v.is_empty() {
        *LATEST.lock().unwrap() = Some((Instant::now(), v.clone()));
    }
    v
}

pub fn downloader() -> Value {
    let version = run(&["--version"], Duration::from_secs(20)).map(|v| v.trim().to_string()).unwrap_or_default();
    let latest = latest();
    let newer = !version.is_empty() && !latest.is_empty() && vkey(&latest) > vkey(&version);
    json!({ "version": version, "latest": latest, "update_available": newer || (version.is_empty() && !latest.is_empty()) })
}

/// The newest yt-dlp from its official GitHub releases into <app home>/bin (used from then on).
pub fn update_downloader() -> Result<Value, String> {
    if jobs::active().iter().any(|j| j.kind == Kind::Download) {
        return Err(tr!("video.update_busy"));
    }
    let asset = if cfg!(target_os = "macos") {
        "yt-dlp_macos"
    } else if cfg!(windows) {
        "yt-dlp.exe"
    } else {
        "yt-dlp_linux"
    };
    let url = format!("https://github.com/yt-dlp/yt-dlp/releases/latest/download/{asset}");
    let fail = |e: String| tr!("video.update_failed", error = e.chars().take(200).collect::<String>());
    let bytes = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| fail(e.to_string()))?
        .get(url)
        .header("User-Agent", "lecture-studio")
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.bytes())
        .map_err(|e| fail(e.to_string()))?;
    let dest = own_bin();
    std::fs::create_dir_all(dest.parent().unwrap()).map_err(|e| fail(e.to_string()))?;
    let tmp = dest.with_extension("download");
    std::fs::write(&tmp, &bytes).map_err(|e| fail(e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).map_err(|e| fail(e.to_string()))?;
    }
    std::fs::rename(&tmp, &dest).map_err(|e| fail(e.to_string()))?;
    *LATEST.lock().unwrap() = None;
    Ok(downloader())
}

// ---------------------------------------------------------------- downloads/

fn used_file() -> PathBuf {
    store::paths().downloads().join(".used.json")
}

/// A Studio job took this downloaded file: it moves from "not used yet" to the rest.
pub fn mark_used(path: &Path) {
    let root = store::paths().downloads();
    let (Ok(p), Ok(root)) = (path.canonicalize(), root.canonicalize()) else { return };
    if !p.starts_with(&root) {
        return;
    }
    let mut used: Vec<String> = read_json(&used_file()).unwrap_or_default();
    let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    if !used.contains(&name) {
        used.push(name);
        let _ = write_json(&used_file(), &used);
    }
}

fn is_media(p: &Path) -> bool {
    p.extension().is_some_and(|e| MEDIA_EXT.contains(&e.to_string_lossy().to_lowercase().as_str()))
}

/// Files the Videos tab downloaded, newest first; the title comes from the file name ("Title [id].mp4").
pub fn list_downloads(page: usize, size: usize, unused_only: bool) -> Value {
    static SUFFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*\[[A-Za-z0-9_-]{11}\]$").unwrap());
    let root = store::paths().downloads();
    let used: Vec<String> = read_json(&used_file()).unwrap_or_default();
    let mut files: Vec<(std::time::SystemTime, PathBuf, u64)> = std::fs::read_dir(&root)
        .map(|r| r.flatten().map(|e| e.path()).filter(|p| p.is_file() && is_media(p)).filter_map(|p| std::fs::metadata(&p).ok().map(|m| (m.modified().unwrap_or(std::time::UNIX_EPOCH), p, m.len()))).collect())
        .unwrap_or_default();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    let items: Vec<Value> = files
        .into_iter()
        .map(|(t, p, len)| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            let stem = p.file_stem().unwrap().to_string_lossy().into_owned();
            let title = SUFFIX.replace(&stem, "").into_owned();
            json!({
                "name": name, "path": p, "title": if title.is_empty() { stem } else { title },
                "size_mb": (len as f64 / 1048576.0 * 10.0).round() / 10.0,
                "downloaded_at": chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%dT%H:%M:%S").to_string(),
                "used": used.contains(&name),
            })
        })
        .filter(|i| !unused_only || i["used"] == false)
        .collect();
    let size = size.clamp(1, 100);
    let page = page.max(1);
    let start = (page - 1) * size;
    json!({ "items": items.iter().skip(start).take(size).collect::<Vec<_>>(), "total": items.len(), "page": page, "size": size })
}

/// Remove one downloaded file (a lesson made of it keeps its own copy).
pub fn delete_download(name: &str) -> bool {
    let Some(file) = Path::new(name).file_name() else { return false };
    let target = store::paths().downloads().join(file);
    if !target.is_file() || !is_media(&target) || std::fs::remove_file(&target).is_err() {
        return false;
    }
    let used: Vec<String> = read_json(&used_file()).unwrap_or_default();
    let name = file.to_string_lossy();
    if used.iter().any(|u| *u == name) {
        let _ = write_json(&used_file(), &used.into_iter().filter(|u| *u != name).collect::<Vec<_>>());
    }
    true
}

#[cfg(test)]
mod tests {
    #[test]
    fn youtube_ids() {
        let id = super::video_id;
        assert_eq!(id("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=1").as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(id("youtu.be/dQw4w9WgXcQ").as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(id("https://youtube.com/shorts/dQw4w9WgXcQ").as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(id("https://example.com/watch?v=dQw4w9WgXcQ"), None);
    }
}
