//! Every prompt Lecture Studio sends to a model (rule 2). Providers never hold prompt text.
//!
//! Editable blocks (BLOCKS: role, style, structure, assistant tasks) can be overridden in Settings → Instructions;
//! the contract (timecode and citation format, part merging) is fixed because the UI parses it. Prompts are English;
//! the output language is a parameter.

pub use super::prompt_texts::*;
use crate::settings::store;

pub fn language_name(code: &str) -> String {
    LANGUAGE_NAMES.iter().find(|(k, _)| *k == code).map(|(_, v)| v.to_string()).unwrap_or_else(|| {
        if code.is_empty() { "the language of the lecture".into() } else { code.into() }
    })
}

fn write_in(language: &str) -> String {
    format!(
        "Write everything in {} — headings, bullets and terms' definitions — whatever the language of the transcript. Keep code, commands and proper names as they are.",
        language_name(language)
    )
}

pub fn is_block(key: &str) -> bool {
    BLOCKS.iter().any(|(k, _, _)| *k == key)
}

pub fn default_of(key: &str) -> &'static str {
    BLOCKS.iter().find(|(k, _, _)| *k == key).map(|(_, _, d)| *d).unwrap_or("")
}

/// Effective block text: the user's override from settings, else the default.
pub fn text(key: &str) -> String {
    let s = store::get();
    match s.prompts.get(key) {
        Some(o) if !o.trim().is_empty() => o.clone(),
        _ => default_of(key).to_string(),
    }
}

fn timing(timed: bool) -> &'static str {
    if timed { TIMECODE_RULE } else { NO_TIMECODE_RULE }
}

fn part_task(timed: bool) -> String {
    PART_NOTES.replace("{block}", if timed { "### [MM:SS] <block>\n- point" } else { "### <block>\n- point" })
}

pub fn audit_system(timed: bool, language: &str) -> String {
    [text("audit.role"), text("audit.style"), text("audit.structure"), timing(timed).into(), write_in(language), "Output only the audit Markdown, no preface.".into()].join("\n\n")
}

pub fn audit_prompt(transcript: &str, timed: bool) -> String {
    let kind = if timed { "Transcript with timecodes of the clean recording" } else { "Transcript" };
    format!("{kind}. Write the audit following the structure.\n\n{transcript}")
}

pub fn chunk_notes_system(timed: bool, language: &str) -> String {
    [text("audit.role"), text("audit.style"), part_task(timed), timing(timed).into(), write_in(language)].join("\n\n")
}

pub fn chunk_notes_prompt(transcript: &str, part: usize, total: usize) -> String {
    format!("Part {part} of {total}.\n\n{transcript}")
}

pub fn merge_system(timed: bool, language: &str) -> String {
    [
        text("audit.role"),
        text("audit.style"),
        text("audit.structure"),
        timing(timed).into(),
        write_in(language),
        "The input is notes on the parts of one lecture. Assemble one audit following the structure. Keep every block and every timecode. Merge duplicates. Output only Markdown.".into(),
    ]
    .join("\n\n")
}

pub fn video_audit_system(timed: bool, has_transcript: bool, part: bool, language: &str) -> String {
    let timing = if timed { if has_transcript { TIMECODE_RULE } else { VIDEO_TIMECODE_RULE } } else { NO_TIMECODE_RULE };
    let task = if part { part_task(timed) } else { text("audit.structure") + "\n\nOutput only the audit Markdown, no preface." };
    [text("audit.role"), text("audit.style"), VIDEO_CONTEXT.into(), task, timing.into(), write_in(language)].join("\n\n")
}

pub fn video_audit_prompt(transcript: &str, part: usize, total: usize) -> String {
    let head = if total > 1 { format!("Part {part} of {total} (the video is attached for this stretch only).") } else { "The lecture video is attached.".into() };
    let body = if transcript.trim().is_empty() { "No transcript — the video only.".into() } else { format!("Transcript of this stretch:\n\n{transcript}") };
    format!("{head} Write the audit.\n\n{body}")
}

pub fn compact_system() -> String {
    text("assistant.compact")
}

pub fn compact_prompt(previous_summary: &str, transcript: &str, limit: usize) -> String {
    let mut parts = vec![COMPACT_CONTRACT.replace("{limit}", &limit.to_string())];
    if !previous_summary.trim().is_empty() {
        parts.push(format!("PREVIOUS SUMMARY:\n{}", previous_summary.trim()));
    }
    parts.push(format!("NEW MESSAGES:\n{transcript}"));
    parts.join("\n\n")
}

pub fn source_head(lesson_id: &str, title: &str) -> String {
    format!("### SOURCE lesson_id={lesson_id} | {title}\n")
}

pub fn source_audit(audit: &str) -> String {
    format!("--- AUDIT ---\n{audit}\n")
}

pub fn source_transcript(transcript: &str) -> String {
    format!("--- TRANSCRIPT ---\n{transcript}\n")
}

pub fn file_head(name: &str, mime: &str, size: u64) -> String {
    format!("### FILE: {name} ({mime}, {size} bytes)")
}

/// A message in the text the compactor reads.
pub fn chat_line(role: &str, content: &str, files: &[String]) -> String {
    let who = if role == "user" { "USER" } else { "ASSISTANT" };
    let attached = if files.is_empty() { String::new() } else { format!(" [files: {}]", files.join(", ")) };
    format!("{who}{attached}:\n{content}")
}

/// A multi-turn chat as one prompt, for a transport that takes a single message (`claude -p`).
pub fn conversation_prompt(messages: &[super::Msg]) -> String {
    if messages.len() == 1 && messages[0].role == "user" {
        return messages[0].content.clone();
    }
    let mut lines: Vec<String> = messages.iter().map(|m| chat_line(&m.role, &m.content, &[])).collect();
    lines.push(CONVERSATION_REPLY.into());
    lines.join("\n\n")
}

/// The question a quick-action button puts into the chat (the interface language).
pub fn default_question(role: &str, ui_language: &str) -> String {
    let table = DEFAULT_QUESTIONS.iter().find(|(l, _)| *l == ui_language).or_else(|| DEFAULT_QUESTIONS.iter().find(|(l, _)| *l == "en")).map(|(_, t)| *t).unwrap_or(&[]);
    table.iter().find(|(k, _)| *k == role).map(|(_, v)| v.to_string()).unwrap_or_default()
}

pub fn assistant_system(role: &str, multi_source: bool, ui_language: &str) -> String {
    let key = format!("assistant.role.{role}");
    let task = text(if is_block(&key) { &key } else { "assistant.role.qa" });
    [
        text("assistant.base"),
        ASSISTANT_LANGUAGE.replace("{language}", &language_name(ui_language)),
        format!("TASK: {task}"),
        (if multi_source { CITATION_MULTI } else { CITATION_SINGLE }).to_string(), // last: nothing editable overrides it
    ]
    .join("\n")
}

pub fn gemini_transcription_instruction(language: &str, vocabulary: &str) -> String {
    let lang = match language {
        "ru" => "in Russian".to_string(),
        "en" => "in English".to_string(),
        l if !l.is_empty() && l != "auto" => format!("in {l}"),
        _ => "in the spoken language".to_string(),
    };
    let vocab = if vocabulary.trim().is_empty() { String::new() } else { format!("\nSpell these terms exactly: {}.", vocabulary.trim()) };
    format!(
        "Transcribe the audio verbatim {lang}. Do not summarize. Punctuate. Split into natural phrases of 3–15 seconds. For each phrase return start_time_mm_ss, end_time_mm_ss, text.{vocab}"
    )
}

/// GET /api/settings/prompts: every editable block with its default and the user's text.
pub fn view() -> serde_json::Value {
    let s = store::get();
    serde_json::Value::Array(
        BLOCKS
            .iter()
            .map(|(key, group, default)| {
                let o = s.prompts.get(*key).filter(|v| !v.is_empty());
                serde_json::json!({ "key": key, "group": group, "default": default, "value": o.map(String::as_str).unwrap_or(default), "modified": o.is_some() })
            })
            .collect(),
    )
}

/// Save (None = back to the default) a block's text.
pub fn set(key: &str, value: Option<String>) -> std::io::Result<()> {
    store::update(|s| match value {
        Some(v) => {
            s.prompts.insert(key.to_string(), v);
        }
        None => {
            s.prompts.remove(key);
        }
    })
    .map(|_| ())
}
