//! The library: projects, lessons and assistant threads in notebook_db.json, lesson artifacts in
//! <data_dir>/output/<job_id>/. Every read-modify-write holds a thread lock and an advisory lock file beside the db
//! (the MCP server is another process writing the same file; the Python one locks the same file, so both can share a
//! library). Reads need neither: writes replace the file atomically. The db stays plain JSON rows: fields this version
//! does not know are kept as they are.

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use fs4::fs_std::FileExt;
use serde_json::{Map, Value, json};

use crate::fs::{now_iso, read_json, read_text, remove_dir, write_json, write_text};
use crate::models::{INBOX_ID, Lesson, LessonFull, LessonPatch, OriginalKind, Project, ProjectCreate, ProjectPatch, Segment};
use crate::settings::{Paths, store};
use crate::timeline::MapEntry;

/// Canonical artifact file names inside a lesson folder.
pub mod artifacts {
    pub const SEGMENTS: &str = "segments.json";
    pub const TIME_MAP: &str = "time_map.json";
    pub const AUDIO: &str = "clean_speech.mp3";
    pub const VIDEO: &str = "clean_video.mp4";
    pub const AUDIT: &str = "lesson_audit.md";
    pub const AUDIT_ORIG_BACKUP: &str = "lesson_audit.orig.md";
    pub const PLAIN: &str = "transcript_plain.txt";
    pub const CLEAN_TS: &str = "transcript_clean_timestamps.txt";
    pub const ORIG_TS: &str = "transcript_orig_timestamps.txt";
    pub const CLEAN_SRT: &str = "transcript_clean.srt";
    pub const ORIG_SRT: &str = "transcript_orig.srt";

    /// download kind -> (file, mime)
    pub fn download(kind: &str) -> Option<(&'static str, &'static str)> {
        Some(match kind {
            "audio" => (AUDIO, "audio/mpeg"),
            "video" => (VIDEO, "video/mp4"),
            "audit" => (AUDIT, "text/markdown; charset=utf-8"),
            "srt" => (CLEAN_SRT, "application/x-subrip; charset=utf-8"),
            "orig_srt" => (ORIG_SRT, "application/x-subrip; charset=utf-8"),
            "txt" => (PLAIN, "text/plain; charset=utf-8"),
            "clean_ts" => (CLEAN_TS, "text/plain; charset=utf-8"),
            "orig_ts" => (ORIG_TS, "text/plain; charset=utf-8"),
            "segments" => (SEGMENTS, "application/json"),
            "time_map" => (TIME_MAP, "application/json"),
            _ => return None,
        })
    }
}

use artifacts as a;

/// The Inbox keeps "" as its name and description until the user sets them (the UI shows them in its own language).
/// Older libraries stored the Russian defaults: those count as unset.
const OLD_INBOX_DEFAULTS: [&str; 3] = ["Входящие", "Неразобранные уроки", "Неразобранные записи"];

fn empty_db() -> Value {
    json!({"projects": [{"id": INBOX_ID, "name": "", "description": "", "created_at": now_iso()}], "lessons": [], "threads": {}})
}

pub type Db = Map<String, Value>;

/// notebook_db.json: the locked transaction, plain reads, and the cross-process change signal.
pub struct LibraryDb;

static LOCK: Mutex<()> = Mutex::new(());

impl LibraryDb {
    fn load(paths: &Paths) -> Db {
        let mut db = match read_json::<Value>(&paths.db()) {
            Some(Value::Object(m)) => m,
            _ => empty_db().as_object().unwrap().clone(),
        };
        db.entry("projects").or_insert_with(|| json!([]));
        db.entry("threads").or_insert_with(|| json!({}));
        // very old libraries kept lessons as an object keyed by id
        let lessons = match db.remove("lessons") {
            Some(Value::Object(m)) => Value::Array(m.into_values().collect()),
            Some(v @ Value::Array(_)) => v,
            _ => json!([]),
        };
        db.insert("lessons".into(), lessons);
        let projects = db.get_mut("projects").and_then(Value::as_array_mut).unwrap();
        if !projects.iter().any(|p| p["id"] == INBOX_ID) {
            projects.insert(0, empty_db()["projects"][0].clone());
        }
        for p in projects.iter_mut().filter(|p| p["id"] == INBOX_ID) {
            for key in ["name", "description"] {
                if p[key].as_str().is_some_and(|v| OLD_INBOX_DEFAULTS.contains(&v)) {
                    p[key] = json!("");
                }
            }
        }
        db
    }

    /// Locked read-modify-write (this process's threads and the MCP server alike). The db is saved after `f`.
    pub fn tx<T>(f: impl FnOnce(&mut Db) -> T) -> std::io::Result<T> {
        let paths = store::paths();
        let _guard = LOCK.lock().unwrap();
        std::fs::create_dir_all(&paths.data_dir)?;
        let lock = OpenOptions::new().create(true).truncate(false).write(true).open(paths.db_lock())?;
        lock.lock_exclusive()?;
        let mut db = Self::load(&paths);
        let out = f(&mut db);
        let saved = write_json(&paths.db(), &db);
        let _ = FileExt::unlock(&lock);
        saved.map(|_| out)
    }

    pub fn read() -> Db {
        let _guard = LOCK.lock().unwrap();
        Self::load(&store::paths())
    }

    /// Called by another process (the MCP server) after it changed the library: the running app reloads.
    pub fn announce_change() {
        let _ = write_text(&store::paths().library_signal(), &uuid::Uuid::new_v4().simple().to_string());
    }

    /// What announce_change wrote last ("" = never); the app polls it and compares.
    pub fn change_signal() -> String {
        read_text(&store::paths().library_signal())
    }
}

fn rows<'a>(db: &'a Db, key: &str) -> &'a Vec<Value> {
    db.get(key).and_then(Value::as_array).expect("normalized by load")
}

fn rows_mut<'a>(db: &'a mut Db, key: &str) -> &'a mut Vec<Value> {
    db.get_mut(key).and_then(Value::as_array_mut).expect("normalized by load")
}

fn threads_mut(db: &mut Db) -> &mut Map<String, Value> {
    db.get_mut("threads").and_then(Value::as_object_mut).expect("normalized by load")
}

/// Where a lesson's files are: its folder, the original recording, the media to play.
pub struct LessonFiles;

impl LessonFiles {
    pub fn dir(job_id: &str) -> PathBuf {
        store::paths().lesson_dir(job_id)
    }

    /// original_file is an absolute path (Eco: left where it was) or a file name inside the lesson folder.
    pub fn original_of(lesson_dir: &Path, original_file: &str) -> PathBuf {
        let p = PathBuf::from(original_file);
        if p.is_absolute() { p } else { lesson_dir.join(p) }
    }

    /// The recording a lesson plays from directly (video "original"), wherever it lives.
    pub fn original(lesson: &Lesson) -> Option<PathBuf> {
        (!lesson.original_file.is_empty()).then(|| Self::original_of(&Self::dir(&lesson.job_id), &lesson.original_file))
    }

    /// The file the player, export and MCP use: the lesson's own copy, else the original recording. None = absent.
    pub fn media(lesson: &Lesson, video: bool) -> Option<PathBuf> {
        let own = Self::dir(&lesson.job_id).join(if video { a::VIDEO } else { a::AUDIO });
        if own.is_file() {
            return Some(own);
        }
        let original = Self::original(lesson)?;
        (original.is_file() && (!video || lesson.original_kind == OriginalKind::Video)).then_some(original)
    }
}

/// Notebooks: list with lesson counts, create, rename, cover, delete (their lessons go to the Inbox).
pub struct Projects;

impl Projects {
    pub fn all() -> Vec<Project> {
        let db = LibraryDb::read();
        let mut counts = std::collections::HashMap::<String, i64>::new();
        for l in rows(&db, "lessons") {
            *counts.entry(l["project_id"].as_str().unwrap_or(INBOX_ID).to_string()).or_default() += 1;
        }
        rows(&db, "projects")
            .iter()
            .filter_map(|p| serde_json::from_value::<Project>(p.clone()).ok())
            .map(|mut p| {
                p.lesson_count = counts.get(&p.id).copied().unwrap_or(0);
                p
            })
            .collect()
    }

    pub fn get(project_id: &str) -> Option<Project> {
        Self::all().into_iter().find(|p| p.id == project_id)
    }

    pub fn create(data: &ProjectCreate) -> std::io::Result<Project> {
        let id = format!("proj_{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let project = Project { id, name: data.name.trim().into(), description: data.description.trim().into(), ..Default::default() };
        let mut row = serde_json::to_value(&project).unwrap();
        row.as_object_mut().unwrap().remove("lesson_count");
        LibraryDb::tx(|db| rows_mut(db, "projects").push(row))?;
        Ok(project)
    }

    pub fn patch(project_id: &str, patch: &ProjectPatch) -> std::io::Result<Option<Project>> {
        let found = LibraryDb::tx(|db| {
            let Some(p) = rows_mut(db, "projects").iter_mut().find(|p| p["id"] == project_id) else { return false };
            if let Some(name) = &patch.name {
                p["name"] = json!(name.trim());
            }
            if let Some(d) = &patch.description {
                p["description"] = json!(d.trim());
            }
            true
        })?;
        Ok(if found { Self::get(project_id) } else { None })
    }

    /// Its lessons go to the Inbox, its chat and cover files go. The Inbox itself cannot be deleted.
    pub fn delete(project_id: &str) -> std::io::Result<bool> {
        if project_id == INBOX_ID {
            return Ok(false);
        }
        let deleted = LibraryDb::tx(|db| {
            let projects = rows_mut(db, "projects");
            let before = projects.len();
            projects.retain(|p| p["id"] != project_id);
            if projects.len() == before {
                return false;
            }
            for l in rows_mut(db, "lessons").iter_mut().filter(|l| l["project_id"] == project_id) {
                l["project_id"] = json!(INBOX_ID);
            }
            threads_mut(db).remove(&format!("project:{project_id}"));
            true
        })?;
        if deleted {
            crate::covers::remove_files(project_id);
        }
        Ok(deleted)
    }

    pub fn set_cover(project_id: &str, cover: &str) -> std::io::Result<Option<Project>> {
        let found = LibraryDb::tx(|db| match rows_mut(db, "projects").iter_mut().find(|p| p["id"] == project_id) {
            Some(p) => {
                p["cover"] = json!(cover);
                true
            }
            None => false,
        })?;
        Ok(if found { Self::get(project_id) } else { None })
    }
}

/// Lessons in the db plus their artifact flags from disk; the full package (transcript, audit, media URLs).
pub struct Lessons;

impl Lessons {
    pub fn all(project_id: Option<&str>, status: Option<&str>, search: Option<&str>) -> Vec<Lesson> {
        let db = LibraryDb::read();
        let q = search.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
        let mut lessons: Vec<Lesson> = rows(&db, "lessons")
            .iter()
            .filter_map(|l| serde_json::from_value::<Lesson>(l.clone()).ok())
            .filter(|l| project_id.is_none_or(|p| p.is_empty() || l.project_id == p))
            .filter(|l| status.is_none_or(|s| s.is_empty() || l.status.as_str() == s))
            .filter(|l| q.as_ref().is_none_or(|q| format!("{}\n{}\n{}", l.title, l.notes, l.tags).to_lowercase().contains(q.as_str())))
            .collect();
        lessons.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        lessons
    }

    pub fn get(lesson_or_job_id: &str) -> Option<Lesson> {
        rows(&LibraryDb::read(), "lessons")
            .iter()
            .find(|l| l["id"] == lesson_or_job_id || l["job_id"] == lesson_or_job_id)
            .and_then(|l| serde_json::from_value(l.clone()).ok())
    }

    pub fn get_full(lesson_or_job_id: &str) -> Option<LessonFull> {
        let mut lesson = Self::get(lesson_or_job_id)?;
        let d = LessonFiles::dir(&lesson.job_id);
        let segments: Vec<Segment> = read_json(&d.join(a::SEGMENTS)).unwrap_or_default();
        // time_map.json is a list; a very old one wrapped it as {"segments": [...]}
        let time_map: Vec<MapEntry> = match read_json::<Value>(&d.join(a::TIME_MAP)) {
            Some(Value::Object(m)) => m.get("segments").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default(),
            Some(v) => serde_json::from_value(v).unwrap_or_default(),
            None => Vec::new(),
        };
        let has_audio = LessonFiles::media(&lesson, false).is_some();
        let has_video = LessonFiles::media(&lesson, true).is_some();
        let source_missing = LessonFiles::original(&lesson).is_some_and(|o| !o.is_file());
        lesson.has_video = has_video;
        let id = lesson.id.clone();
        Some(LessonFull {
            lesson,
            segments,
            time_map,
            lesson_audit_md: read_text(&d.join(a::AUDIT)),
            plain_text: read_text(&d.join(a::PLAIN)),
            clean_timestamps_text: read_text(&d.join(a::CLEAN_TS)),
            orig_timestamps_text: read_text(&d.join(a::ORIG_TS)),
            srt_text: read_text(&d.join(a::CLEAN_SRT)),
            audio_url: has_audio.then(|| format!("/api/lessons/{id}/media/audio")),
            video_url: has_video.then(|| format!("/api/lessons/{id}/media/video")),
            source_missing,
        })
    }

    /// Insert or replace by id; the artifact flags are always recomputed from disk. Fields of the stored row this
    /// version does not know survive.
    pub fn save(lesson: &Lesson) -> std::io::Result<Lesson> {
        let d = LessonFiles::dir(&lesson.job_id);
        let mut lesson = lesson.clone();
        lesson.has_transcription = d.join(a::SEGMENTS).is_file() || d.join(a::PLAIN).is_file();
        lesson.has_audit = d.join(a::AUDIT).is_file();
        lesson.has_video = d.join(a::VIDEO).is_file() || (lesson.original_kind == OriginalKind::Video && !lesson.original_file.is_empty());
        let row = serde_json::to_value(&lesson).unwrap();
        LibraryDb::tx(|db| {
            let rows = rows_mut(db, "lessons");
            match rows.iter_mut().find(|l| l["id"] == lesson.id.as_str()) {
                Some(existing) => {
                    let merged = existing.as_object_mut().unwrap();
                    for (k, v) in row.as_object().unwrap() {
                        merged.insert(k.clone(), v.clone());
                    }
                }
                None => rows.push(row),
            }
        })?;
        Ok(lesson)
    }

    pub fn patch(lesson_id: &str, patch: &LessonPatch) -> std::io::Result<Option<Lesson>> {
        let Some(mut lesson) = Self::get(lesson_id) else { return Ok(None) };
        if let Some(v) = &patch.title {
            lesson.title = v.clone();
        }
        if let Some(v) = &patch.notes {
            lesson.notes = v.clone();
        }
        if let Some(v) = patch.status {
            lesson.status = v;
        }
        if let Some(v) = &patch.project_id {
            lesson.project_id = v.clone();
        }
        if let Some(v) = &patch.tags {
            lesson.tags = v.clone();
        }
        if let Some(b) = &patch.bookmarks {
            let mut b = b.clone();
            b.sort_by(|x, y| x.t.total_cmp(&y.t));
            lesson.bookmarks = b;
        }
        Self::save(&lesson).map(Some)
    }

    pub fn refresh_flags(lesson_id: &str) -> std::io::Result<Option<Lesson>> {
        match Self::get(lesson_id) {
            Some(l) => Self::save(&l).map(Some),
            None => Ok(None),
        }
    }

    pub fn delete(lesson_id: &str, delete_files: bool) -> std::io::Result<bool> {
        let Some(lesson) = Self::get(lesson_id) else { return Ok(false) };
        LibraryDb::tx(|db| {
            rows_mut(db, "lessons").retain(|l| l["id"] != lesson.id.as_str());
            threads_mut(db).remove(&format!("lesson:{}", lesson.id));
        })?;
        if delete_files {
            remove_dir(&LessonFiles::dir(&lesson.job_id));
        }
        Ok(true)
    }

    /// Index lesson folders that exist on disk but not in the db.
    pub fn import_untracked(imported_title: impl Fn(&str) -> String, imported_notes: &str) -> std::io::Result<usize> {
        let output = store::paths().output();
        let Ok(entries) = std::fs::read_dir(&output) else { return Ok(0) };
        let known: std::collections::HashSet<String> =
            rows(&LibraryDb::read(), "lessons").iter().filter_map(|l| l["job_id"].as_str().map(String::from)).collect();
        let mut dirs: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
        dirs.sort();
        let mut count = 0;
        for d in dirs {
            let name = d.file_name().unwrap().to_string_lossy().into_owned();
            if known.contains(&name) || !(d.join(a::AUDIO).is_file() || d.join(a::PLAIN).is_file()) {
                continue;
            }
            let tm: Vec<MapEntry> = read_json(&d.join(a::TIME_MAP)).unwrap_or_default();
            let clean = tm.last().map_or(0.0, |e| e.clean_end);
            let orig = tm.last().map_or(clean, |e| e.orig_end);
            let created = std::fs::metadata(&d)
                .and_then(|m| m.modified())
                .map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%dT%H:%M:%S").to_string())
                .unwrap_or_else(|_| now_iso());
            Self::save(&Lesson {
                id: format!("less_{name}"),
                job_id: name.clone(),
                title: imported_title(&name),
                notes: imported_notes.into(),
                status: crate::models::LessonStatus::ToReview,
                tags: "imported".into(),
                created_at: created,
                orig_duration_sec: orig,
                clean_duration_sec: clean,
                saved_percent: if orig > 0.0 { ((orig - clean) / orig * 1000.0).round() / 10.0 } else { 0.0 },
                ..Default::default()
            })?;
            count += 1;
        }
        Ok(count)
    }
}
