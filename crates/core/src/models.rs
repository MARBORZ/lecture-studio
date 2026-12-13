//! Lessons (NotebookLM sources), projects (notebooks), transcript segments: the shapes of notebook_db.json and of the
//! API. Every field has the Python app's default, so older rows load as they are.

use serde::{Deserialize, Serialize};

use crate::fs::now_iso;
use crate::timeline::MapEntry;

pub const INBOX_ID: &str = "proj_inbox";
pub const BOOKMARK_LABEL_MAX: usize = 20;
pub const SCHEMA_VERSION: i64 = 3; // internal lesson-data format, not the app version

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LessonStatus {
    #[default]
    InProgress,
    ToReview,
    Completed,
}

impl LessonStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InProgress => "in_progress",
            Self::ToReview => "to_review",
            Self::Completed => "completed",
        }
    }
}

/// A user's own mark on the clean timeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bookmark {
    pub id: String,
    pub t: f64,
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum OriginalKind {
    #[default]
    #[serde(rename = "")]
    None,
    Video,
    Audio,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Lesson {
    pub id: String,
    pub job_id: String,
    pub project_id: String,
    pub title: String,
    pub notes: String,
    pub status: LessonStatus,
    pub tags: String,
    pub created_at: String,
    pub orig_duration_sec: f64,
    pub clean_duration_sec: f64,
    pub saved_percent: f64,
    pub has_transcription: bool,
    pub has_audit: bool,
    pub has_video: bool,
    pub schema_version: i64,
    pub bookmarks: Vec<Bookmark>,
    /// false: the lesson plays on the recording's own timeline.
    pub cut_silence: bool,
    /// The recording itself instead of copies (video "original"): an absolute path left where it was (Eco), or a file
    /// name inside the lesson folder (an upload kept as is). "" = clean_speech.mp3 / clean_video.mp4 are used.
    pub original_file: String,
    pub original_kind: OriginalKind,
    /// Detected (or set) language of the lecture, e.g. "en".
    pub speech_language: String,
    /// The language the current audit is written in.
    pub audit_language: String,
}

impl Default for Lesson {
    fn default() -> Self {
        Self {
            id: String::new(),
            job_id: String::new(),
            project_id: INBOX_ID.into(),
            title: "Урок".into(),
            notes: String::new(),
            status: LessonStatus::InProgress,
            tags: String::new(),
            created_at: now_iso(),
            orig_duration_sec: 0.0,
            clean_duration_sec: 0.0,
            saved_percent: 0.0,
            has_transcription: false,
            has_audit: false,
            has_video: false,
            schema_version: 0,
            bookmarks: Vec::new(),
            cut_silence: true,
            original_file: String::new(),
            original_kind: OriginalKind::None,
            speech_language: String::new(),
            audit_language: String::new(),
        }
    }
}

/// One spoken phrase on both timelines (seconds). segments.json is the canonical transcript.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    pub clean_start: f64,
    pub clean_end: f64,
    pub orig_start: f64,
    pub orig_end: f64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LessonFull {
    #[serde(flatten)]
    pub lesson: Lesson,
    pub segments: Vec<Segment>,
    pub time_map: Vec<MapEntry>,
    pub lesson_audit_md: String,
    pub plain_text: String,
    pub clean_timestamps_text: String,
    pub orig_timestamps_text: String,
    pub srt_text: String,
    pub audio_url: Option<String>,
    pub video_url: Option<String>,
    /// Eco: the original file is no longer at its path (relink it).
    pub source_missing: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LessonPatch {
    pub title: Option<String>,
    pub notes: Option<String>,
    pub status: Option<LessonStatus>,
    pub project_id: Option<String>,
    pub tags: Option<String>,
    /// The full list (replaces).
    pub bookmarks: Option<Vec<Bookmark>>,
}

impl LessonPatch {
    /// The same limits the Python API enforced (title 1..=200, bookmark id 1..=32, label <= 20, t >= 0).
    pub fn validate(&self) -> Result<(), String> {
        if let Some(t) = &self.title {
            let n = t.chars().count();
            if n == 0 || n > 200 {
                return Err("title: 1..200 characters".into());
            }
        }
        for b in self.bookmarks.iter().flatten() {
            if b.id.is_empty() || b.id.chars().count() > 32 || b.t < 0.0 || b.label.chars().count() > BOOKMARK_LABEL_MAX {
                return Err("bookmark: id 1..32, t >= 0, label up to 20 characters".into());
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub description: String,
    pub created_at: String,
    pub lesson_count: i64,
    /// Image file name in <data_dir>/covers ("" = none); changes with every new image.
    pub cover: String,
}

impl Default for Project {
    fn default() -> Self {
        Self { id: String::new(), name: String::new(), description: String::new(), created_at: now_iso(), lesson_count: 0, cover: String::new() }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ProjectCreate {
    pub name: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ProjectPatch {
    pub name: Option<String>,
    pub description: Option<String>,
}

pub fn valid_project_name(name: &str) -> bool {
    let n = name.chars().count();
    (1..=120).contains(&n)
}
