//! Export a lesson into a local folder (Obsidian vault layout): audio/ compressed/ content/ srt/ txt/ <Title>.md

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::fs::sanitize_filename;
use crate::jobs;
use crate::settings::{self, store};
use crate::storage::{LessonFiles, Lessons, artifacts as a};
use crate::tr;

/// (artifact, subfolder, name template); audio and video come through LessonFiles::media.
const RULES: [(&str, &str, &str); 9] = [
    (a::TIME_MAP, "compressed", "{title}_time_map.json"),
    (a::SEGMENTS, "compressed", "{title}_segments.json"),
    (a::CLEAN_SRT, "srt", "{title}.srt"),
    (a::ORIG_SRT, "srt", "{title}_orig.srt"),
    (a::PLAIN, "txt", "{title}.txt"),
    (a::CLEAN_TS, "txt", "{title}_timestamps.txt"),
    (a::ORIG_TS, "txt", "{title}_orig_timestamps.txt"),
    (a::AUDIT, "content", "{title}_audit.md"),
    (a::AUDIT, "", "{title}.md"),
];

const FOLDERS: [&str; 5] = ["audio", "compressed", "content", "srt", "txt"];

fn copy(src: &Path, dst: &Path) -> std::io::Result<Option<PathBuf>> {
    if !src.is_file() {
        return Ok(None);
    }
    std::fs::copy(src, dst)?;
    Ok(Some(dst.to_path_buf()))
}

pub fn export_lesson(lesson_id: &str, target_dir: Option<&str>, title: Option<&str>) -> Result<Value, String> {
    let lesson = Lessons::get(lesson_id).ok_or_else(|| tr!("export.lesson_not_found", id = lesson_id))?;
    let target = target_dir.filter(|t| !t.trim().is_empty()).map(String::from).unwrap_or_else(|| store::get().export_dir);
    if target.trim().is_empty() {
        return Err(tr!("export.no_folder"));
    }
    let base = PathBuf::from(settings::expand(&target));
    let safe = sanitize_filename(title.filter(|t| !t.trim().is_empty()).unwrap_or(&lesson.title), "lesson");
    let src = LessonFiles::dir(&lesson.job_id);
    let _activity = jobs::exporting();
    let run = || -> std::io::Result<Vec<String>> {
        for f in FOLDERS {
            std::fs::create_dir_all(base.join(f))?;
        }
        let mut files = Vec::new();
        let video = LessonFiles::media(&lesson, true);
        let audio = LessonFiles::media(&lesson, false);
        for path in [video.clone(), audio.filter(|p| Some(p) != video.as_ref())].into_iter().flatten() {
            let own = path.file_name().is_some_and(|n| n == a::AUDIO || n == a::VIDEO);
            let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
            let name = format!("{safe}{}{ext}", if own { "" } else { "_original" });
            if let Some(d) = copy(&path, &base.join("compressed").join(name))? {
                files.push(d.to_string_lossy().into_owned());
            }
        }
        for (name, sub, tpl) in RULES {
            let dir = if sub.is_empty() { base.clone() } else { base.join(sub) };
            if let Some(d) = copy(&src.join(name), &dir.join(tpl.replace("{title}", &safe)))? {
                files.push(d.to_string_lossy().into_owned());
            }
        }
        Ok(files)
    };
    let files = run().map_err(|e| e.to_string())?;
    tracing::info!("Exported {} files for {} -> {}", files.len(), lesson.id, base.display());
    Ok(json!({ "target_dir": base.to_string_lossy(), "title": safe, "count": files.len(), "files": files }))
}
