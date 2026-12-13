//! Bug reports and ideas from the app to the developer's mail, through the relay (config::FEEDBACK_URL), which
//! owns the mail password and checks the same limits again. The app holds no secret.
//!
//! ```text
//! <feedback>/drafts/<id>/meta.json, files/    a form being filled
//! <feedback>/outbox/<id>/report.json, files/  a report waiting for the relay
//! <feedback>/sent.json                        send times (cooldown, daily limit)
//! ```

use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::fs::{read_json, remove_dir, sanitize_filename, write_json, write_text};
use crate::settings::store;
use crate::{compute, config, tr};

pub const MAX_FILES: usize = 5;
pub const MAX_TOTAL_BYTES: u64 = 4 * 1024 * 1024;
const MAX_FILE_BYTES: u64 = MAX_TOTAL_BYTES;
const MIN_MESSAGE: usize = 10;
const MAX_MESSAGE: usize = 5000;
const MAX_CONTACT: usize = 200;
const MIN_FILL_SEC: f64 = 3.0;
const COOLDOWN_SEC: f64 = 60.0;
const DAILY_LIMIT: usize = 10;
const EXTENSIONS: [&str; 12] = [".png", ".jpg", ".jpeg", ".webp", ".gif", ".heic", ".pdf", ".txt", ".log", ".md", ".json", ".zip"];
const DRAFT_TTL: f64 = 24.0 * 3600.0;
const LOG_TAIL: usize = 200;

static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-f0-9]{12}$").unwrap());
static SECRET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(sk-[A-Za-z0-9_\-]{8,}|AIza[0-9A-Za-z_\-]{20,}|re_[A-Za-z0-9_]{16,}|[A-Za-z0-9_\-]{32,})").unwrap());
static LOCK: Mutex<()> = Mutex::new(());

pub enum Error {
    Bad(String),
    TooSoon(u64),
}

impl Error {
    pub fn message(&self) -> String {
        match self {
            Self::Bad(m) => m.clone(),
            Self::TooSoon(s) => tr!("feedback.too_soon", sec = s),
        }
    }
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn drafts() -> PathBuf {
    config::feedback_dir().join("drafts")
}

fn outbox() -> PathBuf {
    config::feedback_dir().join("outbox")
}

fn draft(id: &str) -> Result<PathBuf, Error> {
    let dir = drafts().join(id);
    if !ID.is_match(id) || !dir.join("meta.json").is_file() {
        return Err(Error::Bad(tr!("feedback.no_draft")));
    }
    Ok(dir)
}

fn files(folder: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(folder.join("files")).map(|r| r.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect()).unwrap_or_default();
    v.sort();
    v
}

fn sent_times() -> Vec<f64> {
    let day_ago = now() - 24.0 * 3600.0;
    read_json::<Vec<f64>>(&config::feedback_dir().join("sent.json")).unwrap_or_default().into_iter().filter(|t| *t > day_ago).collect()
}

/// Seconds until the next report may go.
pub fn retry_after() -> u64 {
    let times = sent_times();
    if times.is_empty() {
        return 0;
    }
    let now = now();
    let mut wait = COOLDOWN_SEC - (now - times.iter().cloned().fold(f64::MIN, f64::max));
    if times.len() >= DAILY_LIMIT {
        wait = wait.max(times.iter().cloned().fold(f64::MAX, f64::min) + 24.0 * 3600.0 - now);
    }
    (wait.max(0.0) + 0.999) as u64
}

fn limits() -> Value {
    json!({
        "max_files": MAX_FILES, "max_file_bytes": MAX_FILE_BYTES, "max_total_bytes": MAX_TOTAL_BYTES, "min_message": MIN_MESSAGE,
        "max_message": MAX_MESSAGE, "max_contact": MAX_CONTACT, "cooldown_sec": COOLDOWN_SEC as u64, "daily_limit": DAILY_LIMIT, "extensions": EXTENSIONS,
    })
}

pub fn new_draft() -> std::io::Result<Value> {
    let id = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
    write_json(&drafts().join(&id).join("meta.json"), &json!({ "created_at": now() }))?;
    Ok(json!({ "id": id, "limits": limits(), "retry_after": retry_after() }))
}

fn clean_name(filename: &str) -> String {
    let base = Path::new(filename).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let n = sanitize_filename(&base, "file");
    if n.is_empty() { "file".into() } else { n }
}

/// Where an upload goes and how many bytes it may have. Refuses type and count.
pub fn file_slot(draft_id: &str, filename: &str) -> Result<(PathBuf, u64), Error> {
    let folder = draft(draft_id)?;
    let name = clean_name(filename);
    let ext = Path::new(&name).extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase())).unwrap_or_default();
    if !EXTENSIONS.contains(&ext.as_str()) {
        return Err(Error::Bad(tr!("feedback.bad_type", types = EXTENSIONS.join(" "))));
    }
    let others: Vec<PathBuf> = files(&folder).into_iter().filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy() != name)).collect();
    if others.len() >= MAX_FILES {
        return Err(Error::Bad(tr!("feedback.too_many", n = MAX_FILES)));
    }
    let used: u64 = others.iter().filter_map(|p| std::fs::metadata(p).ok()).map(|m| m.len()).sum();
    if used >= MAX_TOTAL_BYTES {
        return Err(Error::Bad(too_big()));
    }
    std::fs::create_dir_all(folder.join("files")).map_err(|e| Error::Bad(e.to_string()))?;
    Ok((folder.join("files").join(name), MAX_FILE_BYTES.min(MAX_TOTAL_BYTES - used)))
}

pub fn too_big() -> String {
    tr!("feedback.too_big", mb = MAX_TOTAL_BYTES / 1024 / 1024)
}

pub fn file_info(path: &Path) -> Value {
    json!({ "name": path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), "size": std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) })
}

pub fn remove_file(draft_id: &str, filename: &str) -> Result<(), Error> {
    let _ = std::fs::remove_file(draft(draft_id)?.join("files").join(clean_name(filename)));
    Ok(())
}

pub fn discard(draft_id: &str) {
    if ID.is_match(draft_id) {
        remove_dir(&drafts().join(draft_id));
    }
}

fn diagnostics() -> String {
    let s = store::get();
    let p = compute::plan(s.compute.device, s.compute.cpu_threads, s.compute.quiet);
    let mut lines = vec![
        format!("Lecture Studio {} (Rust)", config::APP_VERSION),
        format!("OS: {} {} ({})", std::env::consts::OS, os_version(), std::env::consts::ARCH),
        format!("Interface: {}", serde_json::to_value(s.ui_language).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default()),
        format!("Recognition: {}", format!("{:?} {} threads={} {}", p.backend, p.gpu_name, p.threads, p.reason).trim()),
    ];
    for name in ["app.log", "server.log"] {
        let text = std::fs::read_to_string(config::logs_dir().join(name)).unwrap_or_default();
        let all: Vec<&str> = text.lines().collect();
        let tail = &all[all.len().saturating_sub(LOG_TAIL)..];
        if !tail.is_empty() {
            lines.push(String::new());
            lines.push(format!("---- {name} (last {} lines)", tail.len()));
            lines.extend(tail.iter().map(|l| l.to_string()));
        }
    }
    SECRET.replace_all(&lines.join("\n"), "***").into_owned()
}

fn os_version() -> String {
    if cfg!(target_os = "macos") {
        crate::proc::command("sw_vers").arg("-productVersion").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
    } else {
        String::new()
    }
}

#[derive(Deserialize)]
pub struct SendForm {
    #[serde(default = "bug")]
    pub kind: String,
    pub message: String,
    #[serde(default)]
    pub contact: String,
    #[serde(default = "yes")]
    pub diagnostics: bool,
    #[serde(default)]
    pub website: String,
}

fn bug() -> String {
    "bug".into()
}
fn yes() -> bool {
    true
}

pub fn send(draft_id: &str, form: SendForm) -> Result<Value, Error> {
    let folder = draft(draft_id)?;
    let meta: Value = read_json(&folder.join("meta.json")).unwrap_or(Value::Null);
    // bots: the hidden field filled, or the form sent before a person could have read it. Answer as if sent.
    if !form.website.trim().is_empty() || now() - meta["created_at"].as_f64().unwrap_or(0.0) < MIN_FILL_SEC {
        tracing::info!("Feedback dropped as automated (honeypot or too fast)");
        discard(draft_id);
        return Ok(json!({ "status": "sent", "outbox": queued().len() }));
    }
    let (message, contact) = (form.message.trim(), form.contact.trim());
    if message.chars().count() < MIN_MESSAGE {
        return Err(Error::Bad(tr!("feedback.too_short", n = MIN_MESSAGE)));
    }
    if message.chars().count() > MAX_MESSAGE || contact.chars().count() > MAX_CONTACT {
        return Err(Error::Bad(tr!("feedback.too_long", n = MAX_MESSAGE)));
    }
    let target = {
        let _g = LOCK.lock().unwrap();
        let wait = retry_after();
        if wait > 0 {
            return Err(Error::TooSoon(wait));
        }
        let s = store::get();
        let report = json!({
            "kind": form.kind, "message": message, "contact": contact, "version": config::APP_VERSION,
            "os": format!("{} {}", std::env::consts::OS, os_version()),
            "language": serde_json::to_value(s.ui_language).unwrap_or(Value::Null), "created_at": now(),
        });
        let io = |e: std::io::Error| Error::Bad(e.to_string());
        if form.diagnostics {
            write_text(&folder.join("files").join("diagnostics.txt"), &diagnostics()).map_err(io)?;
        }
        write_json(&folder.join("report.json"), &report).map_err(io)?;
        let _ = std::fs::remove_file(folder.join("meta.json"));
        std::fs::create_dir_all(outbox()).map_err(io)?;
        let target = outbox().join(draft_id);
        std::fs::rename(&folder, &target).map_err(io)?;
        let mut times = sent_times();
        times.push(now());
        let _ = write_json(&config::feedback_dir().join("sent.json"), &times);
        target
    };
    let delivered = deliver(&target);
    if delivered {
        flush();
    }
    Ok(json!({ "status": if delivered { "sent" } else { "queued" }, "outbox": queued().len() }))
}

fn queued() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(outbox()).map(|r| r.flatten().map(|e| e.path()).filter(|p| p.join("report.json").is_file()).collect()).unwrap_or_default();
    v.sort();
    v
}

/// Post one outbox report to the relay; on success the folder goes. false = keep it for later.
fn deliver(folder: &Path) -> bool {
    let url = std::env::var("LECTURE_STUDIO_FEEDBACK_URL").unwrap_or_else(|_| config::FEEDBACK_URL.into());
    if url.is_empty() {
        return false;
    }
    let report: serde_json::Map<String, Value> = read_json(&folder.join("report.json")).unwrap_or_default();
    let mut form = reqwest::blocking::multipart::Form::new();
    for (k, v) in report {
        form = form.text(k, match v {
            Value::String(s) => s,
            other => other.to_string(),
        });
    }
    for p in files(folder) {
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        let Ok(bytes) = std::fs::read(&p) else { continue };
        let mime = mime_guess::from_path(&p).first_raw().unwrap_or("application/octet-stream");
        if let Ok(part) = reqwest::blocking::multipart::Part::bytes(bytes).file_name(name).mime_str(mime) {
            form = form.part("files", part);
        }
    }
    let res = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()
        .and_then(|c| c.post(&url).header("X-Lecture-Studio", config::APP_VERSION).multipart(form).send());
    match res {
        Ok(r) if r.status().as_u16() < 400 => {
            remove_dir(folder);
            tracing::info!("Feedback delivered");
            true
        }
        Ok(r) => {
            let code = r.status();
            tracing::warn!("Feedback relay answered {code}: {}", r.text().unwrap_or_default().chars().take(300).collect::<String>());
            false
        }
        Err(e) => {
            tracing::warn!("Feedback not delivered ({e}): kept in the outbox");
            false
        }
    }
}

/// Send what waits in the outbox; returns how many went.
pub fn flush() -> usize {
    queued().iter().filter(|f| deliver(f)).count()
}

/// Startup: drop drafts older than a day.
pub fn cleanup() {
    let Ok(entries) = std::fs::read_dir(drafts()) else { return };
    for e in entries.flatten() {
        let created = read_json::<Value>(&e.path().join("meta.json")).and_then(|m| m["created_at"].as_f64()).unwrap_or(0.0);
        if now() - created > DRAFT_TTL {
            remove_dir(&e.path());
        }
    }
}
