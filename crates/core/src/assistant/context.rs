//! Our own context window. The chat APIs are stateless: every question re-sends everything the model should know.
//! This decides what one request carries, within the provider's window (set in tokens per provider; counted here in
//! characters, CHARS_PER_TOKEN each, keeping ANSWER_SHARE free for the reply):
//!
//! ```text
//! system prompt                       fixed
//! session summary + recent messages   up to SHARE_HISTORY (older turns are compressed into a summary)
//! files of this question              up to SHARE_FILES
//! sources (audit + transcript)        everything that is left, split between the selected lessons
//! the question                        as is
//! ```

use serde::Serialize;

use super::{Attachment, ChatMessage, ChatSession, attachments, clen, head};
use crate::ai::{self, CHARS_PER_TOKEN, Chat, Image, Msg, prompts};
use crate::models::LessonFull;
use crate::settings::Provider;
use crate::transcripts;

const SHARE_HISTORY: f64 = 0.25;
const SHARE_FILES: f64 = 0.20;
const SUMMARY_SHARE: f64 = 0.06;
const KEEP_RECENT: usize = 4;
const COMPACT_AT: f64 = 0.9;
const MIN_KEEP: usize = 2;
const CHUNK_SHARE: f64 = 0.5;
const MIN_SOURCE_CHARS: usize = 4000;
const ANSWER_SHARE: f64 = 0.125;

/// What one request carries, in characters, against the provider's window.
#[derive(Debug, Clone, Serialize, Default)]
pub struct Usage {
    pub provider: String,
    pub window: usize,
    pub window_tokens: i64,
    pub total_tokens: usize,
    pub chars_per_token: i64,
    pub system: usize,
    pub sources: usize,
    pub summary: usize,
    pub history: usize,
    pub files: usize,
    pub total: usize,
    pub summarized: usize,
    pub sources_trimmed: bool,
    pub sources_count: usize,
    pub sources_whole: usize,
    pub sources_share: f64,
}

/// What one request may carry, in characters: the window from the settings minus the room for the answer.
pub fn window_for(p: Provider) -> usize {
    (ai::context_tokens(p) as f64 * (1.0 - ANSWER_SHARE) * CHARS_PER_TOKEN as f64) as usize
}

fn recent(s: &ChatSession) -> &[ChatMessage] {
    &s.messages[s.summarized.min(s.messages.len())..]
}

fn history_chars(s: &ChatSession) -> usize {
    clen(&s.summary) + recent(s).iter().map(|m| clen(&m.content)).sum::<usize>()
}

/// The verbatim history is near its share of the window and there is something old to fold.
pub fn needs_compaction(s: &ChatSession, window: usize) -> bool {
    recent(s).len() > MIN_KEEP && history_chars(s) as f64 > window as f64 * SHARE_HISTORY * COMPACT_AT
}

/// How many recent messages stay verbatim: KEEP_RECENT if they fit in half the history share, else fewer.
fn keep_for(s: &ChatSession, window: usize) -> usize {
    let rec = recent(s);
    let mut keep = KEEP_RECENT.min(rec.len());
    while keep > MIN_KEEP && rec[rec.len() - keep..].iter().map(|m| clen(&m.content)).sum::<usize>() as f64 > window as f64 * SHARE_HISTORY / 2.0 {
        keep -= 1;
    }
    keep
}

fn as_text(messages: &[ChatMessage]) -> String {
    messages.iter().map(|m| prompts::chat_line(&m.role, &m.content, &m.attachments.iter().map(|a| a.name.clone()).collect::<Vec<_>>())).collect::<Vec<_>>().join("\n\n")
}

/// Fold all but the last `keep` messages (plus the old summary) into a new summary, chunk by chunk so that the
/// compaction itself never overflows the window.
pub fn compact(chat: &dyn Chat, s: &mut ChatSession, window: usize, keep: Option<usize>) -> ai::Result<()> {
    let keep = keep.unwrap_or_else(|| keep_for(s, window));
    let rec: Vec<ChatMessage> = recent(s).to_vec();
    if rec.len() <= keep {
        return Ok(());
    }
    let fold = rec.len() - keep;
    let limit = ((window as f64 * SUMMARY_SHARE) as usize).max(1500);
    let room = ((window as f64 * CHUNK_SHARE) as usize).saturating_sub(limit).max(4000);
    let mut summary = s.summary.clone();
    let mut chunk: Vec<ChatMessage> = Vec::new();
    let mut size = 0;
    for m in &rec[..fold] {
        let text = head(&as_text(std::slice::from_ref(m)), room); // one giant message: its beginning
        if !chunk.is_empty() && size + clen(&text) > room {
            summary = fold_into(chat, &summary, &chunk, limit)?;
            chunk.clear();
            size = 0;
        }
        size += clen(&text);
        let mut m = m.clone();
        if clen(&text) < clen(&m.content) {
            m.content = text;
        }
        chunk.push(m);
    }
    if !chunk.is_empty() {
        summary = fold_into(chat, &summary, &chunk, limit)?;
    }
    s.summary = summary;
    s.summarized += fold;
    Ok(())
}

fn fold_into(chat: &dyn Chat, summary: &str, messages: &[ChatMessage], limit: usize) -> ai::Result<String> {
    let out = chat.generate_text(&prompts::compact_prompt(summary, &as_text(messages), limit), &prompts::compact_system())?;
    Ok(head(out.trim(), (limit as f64 * 1.2) as usize))
}

pub struct Request {
    pub messages: Vec<Msg>,
    pub system: String,
    pub images: Vec<Image>,
    pub usage: Usage,
}

/// (the lesson's block cut to the budget, whether it was cut, the length of the whole block)
fn source_block(l: &LessonFull, budget: usize) -> (String, bool, usize) {
    let mut transcript = transcripts::compact(&l.segments);
    if transcript.is_empty() {
        transcript = if l.clean_timestamps_text.is_empty() { l.plain_text.clone() } else { l.clean_timestamps_text.clone() };
    }
    let audit = &l.lesson_audit_md;
    let head_text = prompts::source_head(&l.lesson.id, &l.lesson.title);
    let audit_cut = head(audit, budget / 3);
    let audit_part = if audit.is_empty() { String::new() } else { prompts::source_audit(&audit_cut) };
    let rest = budget.saturating_sub(clen(&head_text) + clen(&audit_part)).max(2000);
    let trimmed = clen(&audit_cut) < clen(audit) || clen(&transcript) > rest;
    let whole = clen(&head_text) + if audit.is_empty() { 0 } else { clen(&prompts::source_audit(audit)) } + clen(&prompts::source_transcript(&transcript));
    (format!("{head_text}{audit_part}{}", prompts::source_transcript(&head(&transcript, rest))), trimmed, whole)
}

/// Text of this question's files. Images go to models that can see as images.
fn files_block(files: &[Attachment], vision: bool, budget: usize) -> (String, Vec<Image>) {
    if files.is_empty() {
        return (String::new(), vec![]);
    }
    let per_file = (budget / files.len()).max(2000);
    let mut parts = Vec::new();
    let mut images = Vec::new();
    for f in files {
        let h = prompts::file_head(&f.name, &f.mime, f.size);
        if f.kind == "image" {
            if vision {
                images.push(Image { data: attachments::image_bytes(f), mime: f.mime.clone() });
                parts.push(format!("{h}\n{}", prompts::FILE_IMAGE_ATTACHED));
            } else {
                parts.push(format!("{h}\n{}", prompts::FILE_IMAGE_BLIND));
            }
        } else if f.chars > 0 {
            parts.push(format!("{h}\n{}", head(&attachments::text(f), per_file)));
        } else {
            parts.push(format!("{h}\n{}", prompts::FILE_UNREADABLE));
        }
    }
    (prompts::CTX_FILES.replace("{parts}", &parts.join("\n\n")), images)
}

pub struct Input<'a> {
    pub provider: Provider,
    pub window: usize,
    pub vision: bool,
    pub sources: &'a [LessonFull],
    pub session: &'a ChatSession,
    pub role: &'a str,
    pub multi: bool,
    pub question: &'a str,
    pub new_files: &'a [Attachment],
    pub ui_language: &'a str,
}

pub fn build(i: &Input) -> Request {
    let system = prompts::assistant_system(i.role, i.multi, i.ui_language);
    let s = i.session;
    let summary_block = if s.summary.is_empty() { String::new() } else { prompts::CTX_SUMMARY.replace("{summary}", &s.summary) };
    // the history never takes more than its share: the lesson material keeps its room
    let mut history: Vec<Msg> = recent(s).iter().map(|m| Msg { role: m.role.clone(), content: m.content.clone() }).collect();
    let cap = ((i.window as f64 * SHARE_HISTORY) as usize).saturating_sub(clen(&summary_block));
    while history.len() > MIN_KEEP && history.iter().map(|h| clen(&h.content)).sum::<usize>() > cap {
        let n = if history.len() - 2 >= MIN_KEEP { 2 } else { 1 };
        history.drain(..n);
    }
    let (files, images) = files_block(i.new_files, i.vision, (i.window as f64 * SHARE_FILES) as usize);
    let final_q = if files.is_empty() { i.question.to_string() } else { prompts::CTX_QUESTION.replace("{files}", &files).replace("{question}", i.question) };

    let history_len: usize = history.iter().map(|h| clen(&h.content)).sum();
    let used = clen(&system) + clen(&summary_block) + history_len + clen(&final_q);
    let per_source = i.window.saturating_sub(used).max(MIN_SOURCE_CHARS) / i.sources.len().max(1);
    let blocks: Vec<(String, bool, usize)> = i.sources.iter().map(|l| source_block(l, per_source)).collect();
    let corpus = blocks.iter().map(|b| b.0.as_str()).collect::<Vec<_>>().join("\n\n");
    let whole: usize = blocks.iter().map(|b| b.2).sum();

    let mut messages = vec![Msg::user(prompts::CTX_SOURCES.replace("{corpus}", &corpus)), Msg::assistant(prompts::CTX_SOURCES_ACK)];
    if !summary_block.is_empty() {
        messages.push(Msg::user(summary_block.clone()));
        messages.push(Msg::assistant(prompts::CTX_SUMMARY_ACK));
    }
    messages.extend(history);
    if !i.question.is_empty() {
        messages.push(Msg::user(final_q));
    }

    let mut usage = Usage {
        provider: i.provider.as_str().into(),
        window: i.window,
        window_tokens: ai::context_tokens(i.provider),
        chars_per_token: CHARS_PER_TOKEN,
        system: clen(&system),
        sources: clen(&corpus),
        summary: clen(&summary_block),
        history: history_len,
        files: clen(&files),
        summarized: s.summarized,
        sources_trimmed: blocks.iter().any(|b| b.1),
        sources_count: i.sources.len(),
        sources_whole: blocks.iter().filter(|b| !b.1).count(),
        sources_share: if whole > 0 { (clen(&corpus) as f64 / whole as f64).min(1.0) } else { 1.0 },
        ..Default::default()
    };
    usage.total = usage.system + usage.sources + usage.summary + usage.history + usage.files + clen(i.question);
    usage.total_tokens = usage.total.div_ceil(CHARS_PER_TOKEN as usize);
    Request { messages, system, images, usage }
}
