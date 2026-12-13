//! MCP server `lecture-studio` (stdio): gives AI agents direct access to the local lesson library. The app binary
//! runs it with `--mcp`; Settings → AI → "Connect Claude" writes that command into Claude Desktop / Claude Code.
//! A thin layer over the library: no file logic of its own. All timecodes are on the CLEAN timeline. Every tool that
//! changes the library ends with announce_change(): the running app reloads what is open.

use std::io::{BufRead, Write};

use serde_json::{Value, json};

use crate::ai::output::clean_output;
use crate::fs::{read_json, write_text};
use crate::models::{INBOX_ID, LessonPatch, Segment};
use crate::storage::{LessonFiles, Lessons, LibraryDb, Projects, artifacts as a};
use crate::timeline::{MapEntry, TimeMap, parse_srt};
use crate::{config, export, transcripts};

const INSTRUCTIONS: &str = "Local lecture library. All timecodes are [MM:SS] on the clean timeline.";
const EXTRAS: [&str; 5] = ["segments", "orig_timestamps_text", "srt_text", "plain_text", "time_map"];

fn tools() -> Value {
    let s = |d: &str| json!({ "type": "string", "description": d });
    let opt = |d: &str| json!({ "anyOf": [{ "type": "string" }, { "type": "null" }], "default": null, "description": d });
    json!([
        { "name": "lecture_list_projects",
          "description": "List notebooks (courses) with lesson counts. proj_inbox (Inbox) holds lessons not sorted into a notebook.",
          "inputSchema": { "type": "object", "properties": {} } },
        { "name": "lecture_list_lessons",
          "description": "List lessons. status: in_progress | to_review | completed. search: title/notes/tags substring.",
          "inputSchema": { "type": "object", "properties": { "project_id": opt("Notebook id"), "status": opt("in_progress | to_review | completed"), "search": opt("Substring of title, notes or tags") } } },
        { "name": "lecture_get_lesson_material",
          "description": "Lesson package: metadata, lesson_audit_md and the transcript as clean_timestamps_text ([MM:SS] lines, clean timeline) — enough to read, quote and audit a lesson. The other forms of the same transcript are several times larger, so they come only when asked for in `include`: segments (clean+orig times per phrase), orig_timestamps_text, srt_text (clean SRT), plain_text, time_map.",
          "inputSchema": { "type": "object", "required": ["lesson_id"], "properties": {
              "lesson_id": s("Lesson id (less_...)"),
              "include": { "anyOf": [{ "type": "array", "items": { "enum": EXTRAS } }, { "type": "null" }], "default": null } } } },
        { "name": "lecture_get_clean_audio_track",
          "description": "Absolute path to clean_speech.mp3 (silence removed by Silero VAD) + durations.",
          "inputSchema": { "type": "object", "required": ["lesson_id"], "properties": { "lesson_id": s("Lesson id") } } },
        { "name": "lecture_get_clean_video_track",
          "description": "Absolute path to clean_video.mp4 (jump-cut, H.264 CRF) + durations.",
          "inputSchema": { "type": "object", "required": ["lesson_id"], "properties": { "lesson_id": s("Lesson id") } } },
        { "name": "lecture_search_transcripts",
          "description": "Case-insensitive search across transcripts. Returns '[MM:SS] line' matches per lesson.",
          "inputSchema": { "type": "object", "required": ["query"], "properties": { "query": s("Text to find"), "project_id": opt("Only this notebook") } } },
        { "name": "lecture_save_audit_markdown",
          "description": "Save/replace the lesson audit. Timecodes must be [MM:SS] on the clean timeline; out-of-range ones are dropped.",
          "inputSchema": { "type": "object", "required": ["lesson_id", "audit_markdown"], "properties": { "lesson_id": s("Lesson id"), "audit_markdown": s("The audit in Markdown") } } },
        { "name": "lecture_update_lesson",
          "description": "Partial metadata update. Omitted fields are left unchanged.",
          "inputSchema": { "type": "object", "required": ["lesson_id"], "properties": {
              "lesson_id": s("Lesson id"), "title": opt("New title"), "project_id": opt("Move to this notebook"), "notes": opt("Notes"),
              "status": { "anyOf": [{ "enum": ["in_progress", "to_review", "completed"] }, { "type": "null" }], "default": null }, "tags": opt("Tags") } } },
        { "name": "lecture_export_to_local_folder",
          "description": "Export to audio/ compressed/ content/ srt/ txt/ + <Title>.md. target_dir defaults to Settings → export folder.",
          "inputSchema": { "type": "object", "required": ["lesson_id"], "properties": { "lesson_id": s("Lesson id"), "target_dir": opt("Folder to export into") } } },
        { "name": "lecture_apply_agent_transcription",
          "description": "Apply an agent-made transcription and/or audit, then optionally export.\nsrt_content is converted into segments.json and all transcript files are regenerated;\nsrt_timeline says which timeline its times are on. plain_text is used only without SRT.",
          "inputSchema": { "type": "object", "required": ["lesson_id"], "properties": {
              "lesson_id": s("Lesson id"), "srt_content": opt("SRT text"),
              "srt_timeline": { "enum": ["clean", "orig"], "default": "clean" },
              "plain_text": opt("Plain transcript (used only without SRT)"), "audit_markdown": opt("Audit in Markdown"),
              "target_export_folder": opt("Export here afterwards") } } },
    ])
}

fn not_found(id: &str) -> Value {
    json!({ "error": format!("Урок '{id}' не найден") })
}

fn arg<'a>(args: &'a Value, name: &str) -> Option<&'a str> {
    args.get(name).and_then(|v| v.as_str()).filter(|s| !s.is_empty())
}

fn track(id: &str, video: bool, key: &str) -> Value {
    let Some(l) = Lessons::get(id) else { return not_found(id) };
    let kind = if video { "video" } else { "audio" };
    match LessonFiles::media(&l, video) {
        None => json!({ "error": format!("{kind} отсутствует у урока '{id}' (или исходный файл не найден по сохранённому пути)") }),
        Some(p) => json!({ "lesson_id": l.id, "title": l.title, key: p, "clean_duration_sec": l.clean_duration_sec, "orig_duration_sec": l.orig_duration_sec, "saved_percent": l.saved_percent }),
    }
}

fn duration(sec: f64) -> Option<f64> {
    (sec > 0.0).then_some(sec)
}

pub fn call(name: &str, args: &Value) -> Result<Value, String> {
    let id = arg(args, "lesson_id").unwrap_or("").to_string();
    Ok(match name {
        "lecture_list_projects" => Value::Array(
            Projects::all()
                .into_iter()
                .map(|mut p| {
                    // the Inbox keeps no name of its own (the app shows it in the interface language)
                    if p.id == INBOX_ID && p.name.is_empty() {
                        p.name = "Inbox".into();
                        if p.description.is_empty() {
                            p.description = "Lessons not sorted into a notebook".into();
                        }
                    }
                    serde_json::to_value(p).unwrap()
                })
                .collect(),
        ),
        "lecture_list_lessons" => serde_json::to_value(Lessons::all(arg(args, "project_id"), arg(args, "status"), arg(args, "search"))).unwrap(),
        "lecture_get_lesson_material" => {
            let Some(full) = Lessons::get_full(&id) else { return Ok(not_found(&id)) };
            let include: Vec<String> = args.get("include").and_then(|v| v.as_array()).into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect();
            let mut v = serde_json::to_value(full).unwrap();
            for extra in EXTRAS {
                if !include.iter().any(|i| i == extra) {
                    v.as_object_mut().unwrap().remove(extra);
                }
            }
            v
        }
        "lecture_get_clean_audio_track" => track(&id, false, "audio_path"),
        "lecture_get_clean_video_track" => track(&id, true, "video_path"),
        "lecture_search_transcripts" => {
            let q = arg(args, "query").unwrap_or("").trim().to_lowercase();
            let mut out = Vec::new();
            for l in Lessons::all(arg(args, "project_id"), None, None) {
                let text = Lessons::get_full(&l.id).map(|f| f.clean_timestamps_text).unwrap_or_default();
                let matches: Vec<&str> = text.lines().filter(|line| line.to_lowercase().contains(&q)).map(str::trim).collect();
                if !matches.is_empty() {
                    out.push(json!({ "lesson_id": l.id, "title": l.title, "project_id": l.project_id, "matches": &matches[..matches.len().min(15)], "match_count": matches.len() }));
                }
            }
            Value::Array(out)
        }
        "lecture_save_audit_markdown" => {
            let Some(l) = Lessons::get(&id) else { return Ok(not_found(&id)) };
            let path = LessonFiles::dir(&l.job_id).join(a::AUDIT);
            write_text(&path, &clean_output(arg(args, "audit_markdown").unwrap_or(""), duration(l.clean_duration_sec), true)).map_err(|e| e.to_string())?;
            Lessons::refresh_flags(&l.id).map_err(|e| e.to_string())?;
            LibraryDb::announce_change();
            json!({ "status": "ok", "file_path": path })
        }
        "lecture_update_lesson" => {
            let patch: LessonPatch = serde_json::from_value(json!({
                "title": arg(args, "title"), "project_id": arg(args, "project_id"), "notes": args.get("notes").and_then(|v| v.as_str()),
                "status": arg(args, "status"), "tags": args.get("tags").and_then(|v| v.as_str()),
            }))
            .map_err(|e| e.to_string())?;
            patch.validate()?;
            match Lessons::patch(&id, &patch).map_err(|e| e.to_string())? {
                None => not_found(&id),
                Some(l) => {
                    LibraryDb::announce_change();
                    json!({ "status": "ok", "lesson": l })
                }
            }
        }
        "lecture_export_to_local_folder" => export::export_lesson(&id, arg(args, "target_dir"), None).unwrap_or_else(|e| json!({ "error": e })),
        "lecture_apply_agent_transcription" => {
            let Some(l) = Lessons::get(&id) else { return Ok(not_found(&id)) };
            let dir = LessonFiles::dir(&l.job_id);
            let tm = TimeMap::new(read_json::<Vec<MapEntry>>(&dir.join(a::TIME_MAP)).unwrap_or_default());
            if let Some(srt) = arg(args, "srt_content") {
                let orig = arg(args, "srt_timeline") == Some("orig");
                let segs: Vec<Segment> = parse_srt(srt)
                    .into_iter()
                    .map(|i| {
                        let (cs, ce) = if orig { (tm.orig_to_clean(i.start), tm.orig_to_clean(i.end)) } else { (i.start, i.end) };
                        Segment { clean_start: cs, clean_end: ce, orig_start: tm.clean_to_orig(cs), orig_end: tm.clean_to_orig(ce), text: i.text }
                    })
                    .collect();
                transcripts::write_all(&dir, &segs).map_err(|e| e.to_string())?;
            } else if let Some(plain) = arg(args, "plain_text") {
                write_text(&dir.join(a::PLAIN), &format!("{}\n", plain.trim())).map_err(|e| e.to_string())?;
            }
            if let Some(md) = arg(args, "audit_markdown") {
                write_text(&dir.join(a::AUDIT), &clean_output(md, duration(l.clean_duration_sec), true)).map_err(|e| e.to_string())?;
            }
            Lessons::refresh_flags(&l.id).map_err(|e| e.to_string())?;
            LibraryDb::announce_change();
            let export = arg(args, "target_export_folder").map(|t| export::export_lesson(&l.id, Some(t), None).unwrap_or_else(|e| json!({ "error": e })));
            json!({ "status": "ok", "lesson_id": l.id, "export": export })
        }
        other => return Err(format!("Unknown tool: {other}")),
    })
}

fn handle(msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned()?; // notifications get no answer
    let method = msg["method"].as_str().unwrap_or("");
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": { "name": "lecture-studio", "version": config::APP_VERSION },
            "instructions": INSTRUCTIONS,
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools() })),
        "tools/call" => {
            let name = msg["params"]["name"].as_str().unwrap_or("");
            let args = msg["params"].get("arguments").cloned().unwrap_or(json!({}));
            match std::panic::catch_unwind(|| call(name, &args)) {
                Ok(Ok(v)) => Ok(json!({ "content": [{ "type": "text", "text": serde_json::to_string_pretty(&v).unwrap() }], "isError": false })),
                Ok(Err(e)) => Ok(json!({ "content": [{ "type": "text", "text": e }], "isError": true })),
                Err(_) => Ok(json!({ "content": [{ "type": "text", "text": "internal error" }], "isError": true })),
            }
        }
        "resources/list" => Ok(json!({ "resources": [] })),
        "prompts/list" => Ok(json!({ "prompts": [] })),
        _ => Err(json!({ "code": -32601, "message": format!("Method not found: {method}") })),
    };
    Some(match result {
        Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
        Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": e }),
    })
}

/// Serve MCP over stdin/stdout until the client closes stdin. Nothing else may write to stdout.
pub fn run_stdio() {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(Value::Array(batch)) => {
                let out: Vec<Value> = batch.iter().filter_map(handle).collect();
                (!out.is_empty()).then(|| Value::Array(out))
            }
            Ok(msg) => handle(&msg),
            Err(e) => Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": e.to_string() } })),
        };
        if let Some(r) = reply {
            let _ = writeln!(stdout, "{r}");
            let _ = stdout.flush();
        }
    }
}
