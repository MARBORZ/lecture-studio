//! Notebook cover images: <data_dir>/covers/<project_id>-<hash>.<ext>. The project keeps the file name, so a new image
//! is a new URL (cached forever by the window).

use std::path::PathBuf;

use sha1::{Digest, Sha1};

use crate::models::Project;
use crate::settings::store;
use crate::storage::Projects;
use crate::tr;

pub const MAX_BYTES: usize = 10 * 1024 * 1024;

#[derive(Debug)]
pub enum CoverError {
    NotFound(String),
    Invalid(String),
    Io(std::io::Error),
}

fn kind(data: &[u8]) -> Option<&'static str> {
    if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return Some("webp");
    }
    [(&b"\x89PNG\r\n\x1a\n"[..], "png"), (b"\xff\xd8\xff", "jpg"), (b"GIF87a", "gif"), (b"GIF89a", "gif")]
        .iter()
        .find(|(sig, _)| data.starts_with(sig))
        .map(|(_, ext)| *ext)
}

pub fn mime(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "jpg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "application/octet-stream",
    }
}

pub fn remove_files(project_id: &str) {
    let root = store::paths().covers();
    let Ok(entries) = std::fs::read_dir(root) else { return };
    let prefix = format!("{project_id}-");
    for e in entries.flatten() {
        if e.file_name().to_string_lossy().starts_with(&prefix) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

pub fn save(project_id: &str, data: &[u8]) -> Result<Project, CoverError> {
    if Projects::get(project_id).is_none() {
        return Err(CoverError::NotFound(tr!("project.not_found")));
    }
    if data.is_empty() {
        return Err(CoverError::Invalid(tr!("file.empty")));
    }
    if data.len() > MAX_BYTES {
        return Err(CoverError::Invalid(tr!("cover.too_big")));
    }
    let ext = kind(data).ok_or_else(|| CoverError::Invalid(tr!("cover.format")))?;
    let name = format!("{project_id}-{}.{ext}", &hex::encode(Sha1::digest(data))[..10]);
    remove_files(project_id);
    let dir = store::paths().covers();
    std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(dir.join(&name), data)).map_err(CoverError::Io)?;
    Projects::set_cover(project_id, &name).map_err(CoverError::Io)?.ok_or_else(|| CoverError::NotFound(tr!("project.not_found")))
}

pub fn remove(project_id: &str) -> Result<Project, CoverError> {
    if Projects::get(project_id).is_none() {
        return Err(CoverError::NotFound(tr!("project.not_found")));
    }
    remove_files(project_id);
    Projects::set_cover(project_id, "").map_err(CoverError::Io)?.ok_or_else(|| CoverError::NotFound(tr!("project.not_found")))
}

pub fn file_for(project_id: &str) -> Option<(PathBuf, &'static str)> {
    let project = Projects::get(project_id)?;
    if project.cover.is_empty() {
        return None;
    }
    let path = store::paths().covers().join(&project.cover);
    let ext = path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
    path.is_file().then(|| (path, mime(&ext)))
}
