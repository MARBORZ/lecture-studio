//! Diary: a quick-capture stream of Markdown notes grouped into categories (= folders), Obsidian-compatible. Files are
//! the source of truth; there is no index to drift out of sync.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{Local, NaiveDateTime};
use regex::Regex;
use serde::Serialize;

use crate::fs::{read_text, sanitize_filename, write_text};
use crate::settings::store;
use crate::tr;

pub const INBOX: &str = "Входящие";
const STAMP: &str = "%Y-%m-%d %H%M%S";
pub const PAGE_SIZE_MAX: usize = 100;
static LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug)]
pub enum DiaryError {
    Invalid(String),
    NotFound(String),
    Io(std::io::Error),
}

impl From<std::io::Error> for DiaryError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

type Result<T> = std::result::Result<T, DiaryError>;

#[derive(Debug, Clone, Serialize)]
pub struct Category {
    pub name: String,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    /// "<category>/<file>.md"
    pub id: String,
    pub category: String,
    pub title: String,
    pub excerpt: String,
    pub created_at: String,
    pub updated_at: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Page {
    pub items: Vec<Entry>,
    pub total: usize,
    pub size: usize,
    /// Pass as `after` for the following page; None = this was the last one.
    pub next: Option<String>,
}

fn root() -> PathBuf {
    let root = store::paths().diary();
    let _ = std::fs::create_dir_all(root.join(INBOX));
    root
}

fn category_name(name: &str) -> Result<String> {
    let clean = Regex::new(r"[\\/]+").unwrap().replace_all(name, " ").replace("..", " ");
    let clean = sanitize_filename(&clean, "");
    let clean = Regex::new(r"\s+").unwrap().replace_all(&clean, " ").trim_matches(|c| c == '.' || c == ' ').to_string();
    if clean.is_empty() {
        return Err(DiaryError::Invalid(tr!("diary.empty_category")));
    }
    Ok(clean.chars().take(60).collect())
}

fn category_dir(name: &str, must_exist: bool) -> Result<PathBuf> {
    let d = root().join(category_name(name)?);
    if must_exist && !d.is_dir() {
        return Err(DiaryError::Invalid(tr!("diary.category_not_found", name = name)));
    }
    Ok(d)
}

/// An entry id resolved safely inside the diary root: "<category>/<file>.md", nothing deeper, nothing outside.
fn entry_path(entry_id: &str) -> Result<PathBuf> {
    let root = root().canonicalize()?;
    let parts: Vec<&str> = entry_id.split('/').collect();
    let bad = parts.len() != 2 || parts.iter().any(|p| p.is_empty() || *p == "." || *p == ".." || p.contains('\\')) || !entry_id.ends_with(".md");
    if bad {
        return Err(DiaryError::Invalid(tr!("diary.bad_id")));
    }
    let p = root.join(parts[0]).join(parts[1]);
    if !p.is_file() {
        return Err(DiaryError::NotFound(tr!("diary.entry_not_found")));
    }
    Ok(p)
}

fn title_and_excerpt(text: &str) -> (String, String) {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let Some(first) = lines.first() else { return (tr!("diary.untitled"), String::new()) };
    let title: String = Regex::new(r"^#+\s*").unwrap().replace(first, "").chars().take(90).collect();
    let excerpt: String = lines[1..].join(" ").chars().take(220).collect();
    (title, excerpt)
}

fn iso(t: NaiveDateTime) -> String {
    t.format("%Y-%m-%dT%H:%M:%S").to_string()
}

fn modified(p: &Path) -> NaiveDateTime {
    std::fs::metadata(p).and_then(|m| m.modified()).map(|t| chrono::DateTime::<Local>::from(t).naive_local()).unwrap_or_default()
}

fn created(p: &Path) -> NaiveDateTime {
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let head: String = stem.chars().take(17).collect();
    NaiveDateTime::parse_from_str(&head, STAMP).unwrap_or_else(|_| modified(p))
}

fn entry(p: &Path, text: Option<String>) -> Entry {
    let text = text.unwrap_or_else(|| read_text(p));
    let (title, excerpt) = title_and_excerpt(&text);
    let category = p.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Entry { id: format!("{category}/{name}"), category, title, excerpt, created_at: iso(created(p)), updated_at: iso(modified(p)), text }
}

fn unique_file(dir: &Path, stem: &str) -> PathBuf {
    let mut candidate = dir.join(format!("{stem}.md"));
    let mut n = 2;
    while candidate.exists() {
        candidate = dir.join(format!("{stem}-{n}.md"));
        n += 1;
    }
    candidate
}

fn md_files(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir).map(|it| it.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "md")).collect()).unwrap_or_default()
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir).map(|it| it.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()).unwrap_or_default()
}

pub fn categories() -> Vec<Category> {
    let mut cats: Vec<Category> = subdirs(&root())
        .into_iter()
        .filter_map(|d| {
            let name = d.file_name()?.to_string_lossy().into_owned();
            (!name.starts_with('.')).then(|| Category { count: md_files(&d).len(), name })
        })
        .collect();
    cats.sort_by_key(|c| (c.name != INBOX, c.name.to_lowercase()));
    cats
}

pub fn create_category(name: &str) -> Result<Category> {
    let _g = LOCK.lock().unwrap();
    let d = category_dir(name, false)?;
    if d.exists() {
        return Err(DiaryError::Invalid(tr!("diary.category_exists")));
    }
    std::fs::create_dir_all(&d)?;
    Ok(Category { name: d.file_name().unwrap().to_string_lossy().into_owned(), count: 0 })
}

pub fn rename_category(old: &str, new: &str) -> Result<Category> {
    let _g = LOCK.lock().unwrap();
    let src = category_dir(old, true)?;
    if src.file_name().is_some_and(|n| n == INBOX) {
        return Err(DiaryError::Invalid(tr!("diary.inbox_rename", name = INBOX)));
    }
    let dst = category_dir(new, false)?;
    if dst.exists() {
        return Err(DiaryError::Invalid(tr!("diary.category_exists")));
    }
    std::fs::rename(&src, &dst)?;
    Ok(Category { name: dst.file_name().unwrap().to_string_lossy().into_owned(), count: md_files(&dst).len() })
}

/// Entries are kept: they move to Inbox. Returns how many moved.
pub fn delete_category(name: &str) -> Result<usize> {
    let _g = LOCK.lock().unwrap();
    let src = category_dir(name, true)?;
    if src.file_name().is_some_and(|n| n == INBOX) {
        return Err(DiaryError::Invalid(tr!("diary.inbox_delete", name = INBOX)));
    }
    let inbox = root().join(INBOX);
    let files = md_files(&src);
    for f in &files {
        let stem = f.file_stem().unwrap().to_string_lossy().into_owned();
        std::fs::rename(f, unique_file(&inbox, &stem))?;
    }
    std::fs::remove_dir_all(&src)?;
    Ok(files.len())
}

pub fn entries(category: Option<&str>, query: Option<&str>) -> Result<Vec<Entry>> {
    let dirs = match category.filter(|c| !c.is_empty()) {
        Some(c) => vec![category_dir(c, true)?],
        None => subdirs(&root()),
    };
    let q = query.map(|q| q.trim().to_lowercase()).unwrap_or_default();
    let mut out: Vec<Entry> = dirs
        .iter()
        .flat_map(|d| md_files(d))
        .filter_map(|f| {
            let text = read_text(&f);
            (q.is_empty() || text.to_lowercase().contains(&q)).then(|| entry(&f, Some(text)))
        })
        .collect();
    // the id (the file name) breaks ties within a second: the same order on every read, so pages never overlap
    out.sort_by(|a, b| (&b.created_at, &b.id).cmp(&(&a.created_at, &a.id)));
    Ok(out)
}

/// A page at a time. after = the previous page's `next`: the entries after that one in the order, so an entry
/// written or deleted meanwhile neither repeats one nor skips one.
pub fn page(category: Option<&str>, query: Option<&str>, after: Option<&str>, size: usize) -> Result<Page> {
    let size = size.clamp(1, PAGE_SIZE_MAX);
    let all = entries(category, query)?;
    let total = all.len();
    let rest: Vec<Entry> = match after.filter(|a| !a.is_empty()) {
        Some(cursor) => {
            let (created_at, id) = cursor.split_once('|').unwrap_or((cursor, ""));
            all.into_iter().filter(|e| (e.created_at.as_str(), e.id.as_str()) < (created_at, id)).collect()
        }
        None => all,
    };
    let more = rest.len() > size;
    let items: Vec<Entry> = rest.into_iter().take(size).collect();
    let next = if more { items.last().map(|e| format!("{}|{}", e.created_at, e.id)) } else { None };
    Ok(Page { items, total, size, next })
}

pub fn get(entry_id: &str) -> Result<Entry> {
    Ok(entry(&entry_path(entry_id)?, None))
}

pub fn create(category: &str, text: &str) -> Result<Entry> {
    let _g = LOCK.lock().unwrap();
    let d = category_dir(if category.is_empty() { INBOX } else { category }, true)?;
    let p = unique_file(&d, &Local::now().format(STAMP).to_string());
    write_text(&p, &format!("{}\n", text.trim_end()))?;
    Ok(entry(&p, None))
}

pub fn update(entry_id: &str, text: Option<&str>, category: Option<&str>) -> Result<Entry> {
    let _g = LOCK.lock().unwrap();
    let mut p = entry_path(entry_id)?;
    if let Some(t) = text {
        write_text(&p, &format!("{}\n", t.trim_end()))?;
    }
    if let Some(c) = category.filter(|c| !c.is_empty()) {
        let current = p.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if category_name(c)? != current {
            let target = unique_file(&category_dir(c, true)?, &p.file_stem().unwrap().to_string_lossy());
            std::fs::rename(&p, &target)?;
            p = target;
        }
    }
    Ok(entry(&p, None))
}

pub fn delete(entry_id: &str) -> Result<()> {
    let _g = LOCK.lock().unwrap();
    std::fs::remove_file(entry_path(entry_id)?)?;
    Ok(())
}
