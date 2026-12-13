//! File helpers. Writes are atomic (a temp file beside the target, then a rename), as in the Python app, so a reader in
//! another process (the MCP server) never sees half a file. JSON is written with a 2-space indent, UTF-8 unescaped.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;

pub fn read_text(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

pub fn write_text(path: &Path, content: &str) -> io::Result<PathBuf> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!("{name}.{}.tmp", &uuid::Uuid::new_v4().simple().to_string()[..8]));
    let result = fs::write(&tmp, content).and_then(|_| replace(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp); // left only by a failed write or rename
    }
    result.map(|_| path.to_path_buf())
}

/// Windows refuses the rename while another process has the target open: retry briefly.
fn replace(src: &Path, dst: &Path) -> io::Result<()> {
    let mut last = None;
    for _ in 0..20 {
        match fs::rename(src, dst) {
            Ok(()) => return Ok(()),
            Err(e) if cfg!(windows) && e.kind() == io::ErrorKind::PermissionDenied => {
                last = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| io::Error::other("rename failed")))
}

/// The file's JSON, or None when it is missing or not valid JSON of that shape.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

pub fn write_json<T: Serialize + ?Sized>(path: &Path, data: &T) -> io::Result<PathBuf> {
    let text = serde_json::to_string_pretty(data).map_err(io::Error::other)?;
    write_text(path, &text)
}

pub fn remove_file(path: &Path) -> bool {
    fs::remove_file(path).is_ok()
}

pub fn remove_dir(path: &Path) -> bool {
    fs::remove_dir_all(path).is_ok()
}

/// A name that is safe as one path component on every OS.
pub fn sanitize_filename(name: &str, fallback: &str) -> String {
    let clean: String = name.chars().map(|c| if r#"\/*?:"<>|"#.contains(c) { '_' } else { c }).collect();
    let clean = clean.trim();
    if clean.is_empty() { fallback.to_string() } else { clean.to_string() }
}

pub fn now_iso() -> String {
    chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_is_written_like_python_does() {
        let dir = std::env::temp_dir().join(format!("ls-fs-{}", uuid::Uuid::new_v4()));
        let p = dir.join("a.json");
        write_json(&p, &serde_json::json!({"b": 1.0, "a": ["й"]})).unwrap();
        assert_eq!(read_text(&p), "{\n  \"b\": 1.0,\n  \"a\": [\n    \"й\"\n  ]\n}");
        remove_dir(&dir);
    }

    #[test]
    fn sanitize() {
        assert_eq!(sanitize_filename(" a/b:c ", "x"), "a_b_c");
        assert_eq!(sanitize_filename("  ", "x"), "x");
    }
}
