//! Jobs: the live list (in memory, newest first), cancel requests, the history file (job_history.json, the same one
//! the Python app writes), and the activity counters that say whether the system is busy.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::fs::{now_iso, read_json, write_json};
use crate::settings::store;
use crate::tr;

const MAX_LIVE_FINISHED: usize = 50;
const HISTORY_KEEP: usize = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    #[default]
    Pending,
    Processing,
    Completed,
    Error,
    Cancelled,
}

impl Status {
    pub fn active(self) -> bool {
        matches!(self, Self::Pending | Self::Processing)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Process,
    Audit,
    Download,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    #[default]
    Queued,
    Download,
    Extract,
    Vad,
    Audio,
    Video,
    Transcribe,
    Audit,
    Save,
    Done,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Stats {
    pub orig_duration_sec: f64,
    pub clean_duration_sec: f64,
    pub saved_percent: f64,
    pub speech_segments_count: usize,
    pub has_video: bool,
    pub fps: f64,
    pub orig_video_size_mb: f64,
    pub clean_video_size_mb: f64,
    pub video_saved_percent: f64,
    pub video_encoder: String,
    pub av_drift_sec: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    pub id: String,
    pub kind: Kind,
    pub title: String,
    pub status: Status,
    pub stage: Stage,
    pub stages: Vec<Stage>,
    pub progress: i64,
    pub message: String,
    pub error: Option<String>,
    pub warning: Option<String>,
    pub stats: Option<Stats>,
    pub lesson_id: Option<String>,
    /// A download: the saved file, for the Studio.
    pub media_path: Option<String>,
    pub created_at: String,
    pub finished_at: Option<String>,
    pub cancel_requested: bool,
}

impl Default for Job {
    fn default() -> Self {
        Self {
            id: String::new(),
            kind: Kind::Process,
            title: String::new(),
            status: Status::Pending,
            stage: Stage::Queued,
            stages: Vec::new(),
            progress: 0,
            message: String::new(),
            error: None,
            warning: None,
            stats: None,
            lesson_id: None,
            media_path: None,
            created_at: now_iso(),
            finished_at: None,
            cancel_requested: false,
        }
    }
}

#[derive(Debug)]
pub struct QueueFull(pub String);

static JOBS: Mutex<Vec<Job>> = Mutex::new(Vec::new()); // oldest first
static UPLOADS: AtomicUsize = AtomicUsize::new(0);
static EXPORTS: AtomicUsize = AtomicUsize::new(0);

/// Queue a job; the count and the insert are one step, so parallel requests cannot overshoot the limit.
pub fn create(kind: Kind, title: &str, stages: Vec<Stage>) -> Result<Job, QueueFull> {
    let limit = store::get().queue_limit as usize;
    let job = Job { id: uuid::Uuid::new_v4().simple().to_string()[..8].into(), kind, title: title.into(), stages, message: tr!("job.queued"), ..Default::default() };
    let mut jobs = JOBS.lock().unwrap();
    if jobs.iter().filter(|j| j.status.active()).count() >= limit {
        return Err(QueueFull(tr!("queue.full", n = limit)));
    }
    jobs.push(job.clone());
    let finished: Vec<String> = jobs.iter().filter(|j| !j.status.active()).map(|j| j.id.clone()).collect();
    let extra = jobs.len().saturating_sub(MAX_LIVE_FINISHED);
    for id in finished.into_iter().take(extra) {
        jobs.retain(|j| j.id != id);
    }
    Ok(job)
}

pub fn get(id: &str) -> Option<Job> {
    JOBS.lock().unwrap().iter().find(|j| j.id == id).cloned()
}

/// Newest first.
pub fn list() -> Vec<Job> {
    JOBS.lock().unwrap().iter().rev().cloned().collect()
}

pub fn active() -> Vec<Job> {
    list().into_iter().filter(|j| j.status.active()).collect()
}

/// Change a job; reaching a final status stamps finished_at and appends it to the history.
pub fn update(id: &str, f: impl FnOnce(&mut Job)) {
    let mut jobs = JOBS.lock().unwrap();
    let Some(job) = jobs.iter_mut().find(|j| j.id == id) else { return };
    let (was_final, before) = (!job.status.active(), job.status);
    f(job);
    if was_final && job.status.active() {
        job.status = before; // a late progress line never brings a finished job back to life
    }
    if !was_final && !job.status.active() {
        job.finished_at.get_or_insert_with(now_iso);
        remember(job);
    }
}

/// A running job stops at its next check (FFmpeg and AI requests at once); a queued one is cancelled right away
/// (its worker skips it), not left waiting behind the jobs before it.
pub fn request_cancel(id: &str) -> bool {
    let mut jobs = JOBS.lock().unwrap();
    let Some(j) = jobs.iter_mut().find(|j| j.id == id && j.status.active()) else { return false };
    j.cancel_requested = true;
    if j.status == Status::Pending {
        j.status = Status::Cancelled;
        j.message = tr!("job.cancelled");
        j.finished_at = Some(now_iso());
        let done = j.clone();
        drop(jobs);
        remember(&done);
    } else {
        j.message = tr!("job.cancelling");
    }
    true
}

pub fn cancel_requested(id: &str) -> bool {
    JOBS.lock().unwrap().iter().any(|j| j.id == id && j.cancel_requested)
}

/// Append a finished job to the history file (newest last on disk). A full disk must not fail the job.
fn remember(job: &Job) {
    let path = store::paths().job_history();
    let mut items: Vec<Value> = read_json(&path).unwrap_or_default();
    items.retain(|i| i.get("id").and_then(Value::as_str) != Some(job.id.as_str()));
    items.push(serde_json::to_value(job).unwrap());
    let start = items.len().saturating_sub(HISTORY_KEEP);
    let _ = write_json(&path, &items[start..]);
}

/// Take finished jobs off the Studio's list (they stay in the history).
pub fn clear_finished() -> usize {
    let mut jobs = JOBS.lock().unwrap();
    let before = jobs.len();
    jobs.retain(|j| j.status.active());
    before - jobs.len()
}

pub fn history(page: usize, size: usize) -> Value {
    let (page, size) = (page.max(1), size.clamp(1, 100));
    let items: Vec<Value> = read_json(&store::paths().job_history()).unwrap_or_default();
    let total = items.len();
    let slice: Vec<Value> = items.into_iter().rev().skip((page - 1) * size).take(size).collect();
    serde_json::json!({ "items": slice, "total": total, "page": page, "size": size })
}

pub fn clear_history() {
    let _ = write_json(&store::paths().job_history(), &serde_json::json!([]));
}

/// Counts an upload or an export in progress for as long as the guard lives.
pub struct Activity(&'static AtomicUsize);

impl Drop for Activity {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

pub fn uploading() -> Activity {
    UPLOADS.fetch_add(1, Ordering::SeqCst);
    Activity(&UPLOADS)
}

pub fn exporting() -> Activity {
    EXPORTS.fetch_add(1, Ordering::SeqCst);
    Activity(&EXPORTS)
}

/// Why the system is busy (jobs running or waiting, uploads, exports): [] = idle.
pub fn busy_reasons() -> Vec<Value> {
    let mut out: Vec<Value> = active()
        .iter()
        .map(|j| serde_json::json!({ "kind": "job", "label": format!("{}: {}", j.title, serde_json::to_value(j.stage).unwrap().as_str().unwrap_or("")), "progress": j.progress }))
        .collect();
    let uploads = UPLOADS.load(Ordering::SeqCst);
    if uploads > 0 {
        out.push(serde_json::json!({ "kind": "upload", "label": tr!("busy.uploads", n = uploads), "progress": null }));
    }
    let exports = EXPORTS.load(Ordering::SeqCst);
    if exports > 0 {
        out.push(serde_json::json!({ "kind": "export", "label": tr!("busy.exports", n = exports), "progress": null }));
    }
    out
}
