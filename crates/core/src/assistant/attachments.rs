//! Chat attachments: any file can be attached; readable formats are turned into text for the model.
//!
//! ```text
//! <data_dir>/sessions/<session>/local_session_src/<id>/<file>        the original file (downloadable)
//! <data_dir>/sessions/<session>/local_session_src/<id>/meta.json     Attachment
//! <data_dir>/sessions/<session>/local_session_src/<id>/content.txt   extracted text (when readable)
//! ```
//!
//! An upload without a session waits in <data_dir>/attachments/<id>/ and moves into the session when sent (adopt).
//! Images are not turned into text: they go to models that can see.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use regex::Regex;

use super::{Attachment, Error, Result, chats};
use crate::fs::{read_json, sanitize_filename, write_json, write_text};
use crate::settings::store;
use crate::tr;

pub const MAX_TEXT: usize = 200_000;
pub const MAX_BYTES: u64 = 500 * 1024 * 1024;
const ORPHAN_TTL: Duration = Duration::from_secs(24 * 3600);
pub const SESSION_FILES: &str = "local_session_src";

const IMAGE_EXT: &[&str] = &[".png", ".jpg", ".jpeg", ".webp", ".gif", ".heic", ".heif"];
const TEXT_EXT: &[&str] = &[
    ".txt", ".md", ".markdown", ".csv", ".tsv", ".json", ".yaml", ".yml", ".toml", ".ini", ".cfg", ".env", ".xml", ".html", ".htm", ".css", ".scss",
    ".srt", ".vtt", ".log", ".sql", ".sh", ".zsh", ".bash", ".ps1", ".bat", ".py", ".ipynb", ".js", ".jsx", ".ts", ".tsx", ".java", ".kt", ".go",
    ".rs", ".c", ".h", ".cpp", ".hpp", ".cs", ".rb", ".php", ".swift", ".dart", ".lua", ".r", ".m", ".tex", ".rst", ".gitignore", ".dockerfile",
    ".vue", ".svelte", ".mjs", ".cjs", ".scala", ".pl", ".gradle", ".proto", ".graphql",
];

static ATT_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-f0-9]{12}$").unwrap());

/// Uploads not yet in a session.
pub fn root() -> PathBuf {
    store::paths().attachments()
}

pub fn session_files_dir(session_id: &str) -> Result<PathBuf> {
    Ok(chats::folder(session_id)?.join(SESSION_FILES))
}

/// Reserve an id and a target path for an incoming upload: in the session's folder when it is known.
pub fn new_slot(filename: &str, session_id: &str) -> Result<(String, PathBuf)> {
    let id = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
    let base = if session_id.is_empty() { root() } else { session_files_dir(session_id)? };
    let dir = base.join(&id);
    std::fs::create_dir_all(&dir)?;
    let name = Path::new(filename).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Ok((id, dir.join(sanitize_filename(&name, "file"))))
}

// ---------------- extractors ----------------

fn decode(data: &[u8]) -> Option<String> {
    if data[..data.len().min(8192)].contains(&0) {
        return None;
    }
    let data = data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(data);
    if let Ok(s) = std::str::from_utf8(data) {
        return Some(s.to_string());
    }
    // a cut multi-byte character at the end of the head we read
    if let Err(e) = std::str::from_utf8(data)
        && e.error_len().is_none() {
            return Some(String::from_utf8_lossy(&data[..e.valid_up_to()]).into_owned());
        }
    // cp1251 (Russian Windows files)
    Some(data.iter().map(|&b| cp1251(b)).collect())
}

fn cp1251(b: u8) -> char {
    match b {
        0..=0x7F => b as char,
        0xC0..=0xFF => char::from_u32(0x0410 + (b - 0xC0) as u32).unwrap(),
        0xA8 => 'Ё',
        0xB8 => 'ё',
        0xB9 => '№',
        _ => char::from_u32(b as u32).unwrap_or('?'),
    }
}

static TAG_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"</(w:p|a:p|row)>").unwrap());
static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());
static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ \t]+").unwrap());
static SLIDE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^ppt/slides/slide(\d+)\.xml$").unwrap());

fn xml_text(xml: &str) -> String {
    let t = TAG_END.replace_all(xml, "\n");
    let t = TAG.replace_all(&t, "");
    SPACES.replace_all(&t, " ").trim().replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'")
}

fn office(path: &Path, ext: &str) -> std::result::Result<String, String> {
    let mut z = zip::ZipArchive::new(std::fs::File::open(path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let names: Vec<String> = z.file_names().map(String::from).collect();
    let mut members: Vec<String> = match ext {
        ".docx" => names.into_iter().filter(|n| n == "word/document.xml").collect(),
        ".xlsx" => names.into_iter().filter(|n| n == "xl/sharedStrings.xml").collect(),
        _ => names.into_iter().filter(|n| SLIDE.is_match(n)).collect(),
    };
    members.sort_by_key(|n| SLIDE.captures(n).and_then(|c| c[1].parse::<u32>().ok()).unwrap_or(0));
    let mut parts = Vec::new();
    for m in members {
        let mut s = String::new();
        z.by_name(&m).map_err(|e| e.to_string())?.read_to_string(&mut s).map_err(|e| e.to_string())?;
        parts.push(xml_text(&s));
    }
    Ok(parts.join("\n\n"))
}

fn pdf(path: &Path) -> std::result::Result<String, String> {
    let pages = pdf_extract::extract_text_by_pages(path).map_err(|e| e.to_string())?;
    Ok(pages.iter().enumerate().map(|(i, p)| format!("[page {}]\n{}", i + 1, p.trim())).collect::<Vec<_>>().join("\n\n"))
}

fn ext_of(path: &Path) -> String {
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    match path.extension() {
        Some(e) => format!(".{}", e.to_string_lossy().to_lowercase()),
        None if name.starts_with('.') => name,
        None => String::new(),
    }
}

fn mostly_printable(text: &str) -> bool {
    let sample: Vec<char> = text.chars().take(4000).collect();
    !sample.is_empty() && sample.iter().filter(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t')).count() as f64 / sample.len() as f64 > 0.95
}

/// -> (kind, extracted text, note)
fn classify(path: &Path) -> (String, String, String) {
    let ext = ext_of(path);
    if IMAGE_EXT.contains(&ext.as_str()) {
        return ("image".into(), String::new(), tr!("attachment.image"));
    }
    if matches!(ext.as_str(), ".pdf" | ".docx" | ".pptx" | ".xlsx") {
        // pdf-extract can panic on unusual files: a damaged document must not take the server down
        let p = path.to_path_buf();
        let e = ext.clone();
        let result = std::panic::catch_unwind(move || if e == ".pdf" { pdf(&p) } else { office(&p, &e) }).unwrap_or_else(|_| Err("panic".into()));
        return match result {
            Ok(t) => ("document".into(), t, String::new()),
            Err(err) => {
                tracing::warn!("Extract failed for {}: {err}", path.display());
                ("binary".into(), String::new(), tr!("attachment.unreadable_doc"))
            }
        };
    }
    let mut data = Vec::new();
    if let Ok(f) = std::fs::File::open(path) {
        let _ = f.take((MAX_TEXT * 4) as u64).read_to_end(&mut data); // only the head: a big video is not loaded
    }
    match decode(&data) {
        Some(t) if TEXT_EXT.contains(&ext.as_str()) || mostly_printable(&t) => ("text".into(), t, String::new()),
        _ => ("binary".into(), String::new(), tr!("attachment.binary")),
    }
}

pub fn register(id: &str, path: &Path, session_id: &str) -> Result<Attachment> {
    let (kind, mut text, mut note) = classify(path);
    if text.chars().count() > MAX_TEXT {
        text = text.chars().take(MAX_TEXT).collect();
        note = tr!("attachment.truncated", k = MAX_TEXT / 1000);
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let att = Attachment {
        id: id.into(),
        mime: mime_guess::from_path(path).first_raw().unwrap_or("application/octet-stream").into(),
        size: std::fs::metadata(path)?.len(),
        name,
        kind,
        chars: text.chars().count(),
        note,
        session: session_id.into(),
    };
    let dir = path.parent().unwrap();
    if !text.is_empty() {
        write_text(&dir.join("content.txt"), &text)?;
    }
    write_json(&dir.join("meta.json"), &att)?;
    Ok(att)
}

// ---------------- access ----------------

fn check_id(id: &str) -> Result<()> {
    if ATT_ID.is_match(id) { Ok(()) } else { Err(Error::Bad(tr!("attachment.bad_id"))) }
}

fn folder(att: &Attachment) -> Result<PathBuf> {
    check_id(&att.id)?;
    Ok(if att.session.is_empty() { root() } else { session_files_dir(&att.session)? }.join(&att.id))
}

fn read(dir: &Path) -> Option<Attachment> {
    read_json(&dir.join("meta.json"))
}

/// An upload waiting for a session, or a file of the given session (another session's file is not found).
pub fn get(id: &str, session_id: &str) -> Result<Option<Attachment>> {
    check_id(id)?;
    if let Some(a) = read(&root().join(id)) {
        return Ok(Some(a));
    }
    if session_id.is_empty() {
        return Ok(None);
    }
    Ok(read(&session_files_dir(session_id)?.join(id)))
}

/// Wherever it is (downloads from the chat history).
pub fn find(id: &str) -> Result<Option<Attachment>> {
    check_id(id)?;
    if let Some(a) = read(&root().join(id)) {
        return Ok(Some(a));
    }
    let sessions = store::paths().sessions();
    let Ok(entries) = std::fs::read_dir(&sessions) else { return Ok(None) };
    for e in entries.flatten() {
        let dir = e.path().join(SESSION_FILES).join(id);
        if let Some(a) = read(&dir) {
            return Ok(Some(a));
        }
    }
    Ok(None)
}

/// Every file of the session, oldest first (the folder is the source of truth).
pub fn of_session(session_id: &str) -> Vec<Attachment> {
    let Ok(base) = session_files_dir(session_id) else { return vec![] };
    let Ok(entries) = std::fs::read_dir(&base) else { return vec![] };
    let mut dirs: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        .filter_map(|d| std::fs::metadata(d.join("meta.json")).and_then(|m| m.modified()).ok().map(|t| (t, d)))
        .collect();
    dirs.sort();
    dirs.into_iter().filter_map(|(_, d)| read(&d)).collect()
}

/// Move an upload into the session's folder (no-op for a file that is already there).
pub fn adopt(att: Attachment, session_id: &str) -> std::io::Result<Attachment> {
    if !att.session.is_empty() {
        return Ok(att);
    }
    let target = session_files_dir(session_id).map_err(|e| std::io::Error::other(e.to_string()))?.join(&att.id);
    std::fs::create_dir_all(target.parent().unwrap())?;
    let from = root().join(&att.id);
    if std::fs::rename(&from, &target).is_err() {
        copy_dir(&from, &target)?;
        std::fs::remove_dir_all(&from)?;
    }
    let moved = Attachment { session: session_id.into(), ..att };
    write_json(&target.join("meta.json"), &moved)?;
    Ok(moved)
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)?.flatten() {
        std::fs::copy(e.path(), to.join(e.file_name()))?;
    }
    Ok(())
}

pub fn file_path(att: &Attachment) -> Result<PathBuf> {
    Ok(folder(att)?.join(&att.name))
}

pub fn text(att: &Attachment) -> String {
    folder(att).ok().and_then(|d| std::fs::read_to_string(d.join("content.txt")).ok()).unwrap_or_default()
}

pub fn image_bytes(att: &Attachment) -> Vec<u8> {
    file_path(att).ok().and_then(|p| std::fs::read(p).ok()).unwrap_or_default()
}

pub fn remove(att: &Attachment) {
    if let Ok(d) = folder(att) {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// Remove uploads that never reached a session (older than a day). Runs at startup.
pub fn cleanup_orphans() -> usize {
    let Ok(entries) = std::fs::read_dir(root()) else { return 0 };
    let mut removed = 0;
    for e in entries.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > ORPHAN_TTL);
        if e.path().is_dir() && old && std::fs::remove_dir_all(e.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}
