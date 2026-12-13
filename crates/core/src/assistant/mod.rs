//! NotebookLM-style assistant: answers grounded in selected lesson sources, with citations.
//!
//!   project:<id>  sources are lessons of the notebook (subset selectable), citations [[lesson_id@MM:SS]]
//!   lesson:<id>   one source, citations [MM:SS]
//!
//! Each thread has sessions (chats.rs); what one request carries is decided by context.rs; files in attachments.rs.
//! A streamed answer is asked and saved by a thread of its own: a dropped connection stops the relay, not the answer.

pub mod attachments;
pub mod chats;
pub mod context;

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ai::{self, output::strip_emoji, prompts};
use crate::fs::now_iso;
use crate::models::LessonFull;
use crate::settings::{Provider, store};
use crate::storage::Lessons;
use crate::timeline::normalize_timecodes;
use crate::tr;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Attachment {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub mime: String,
    /// text | document | image | binary
    pub kind: String,
    /// extracted text length
    pub chars: usize,
    pub note: String,
    /// the session whose local_session_src/ holds it; "" = an upload not yet in a session
    pub session: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatMessage {
    pub id: String,
    pub role: String,
    pub content: String,
    pub created_at: String,
    pub sources: Vec<String>,
    pub attachments: Vec<Attachment>,
    pub assistant_role: String,
    pub provider: Option<String>,
    pub model: Option<String>,
}

impl Default for ChatMessage {
    fn default() -> Self {
        Self {
            id: String::new(),
            role: "user".into(),
            content: String::new(),
            created_at: now_iso(),
            sources: vec![],
            attachments: vec![],
            assistant_role: "qa".into(),
            provider: None,
            model: None,
        }
    }
}

/// One branch of a thread: its own history, summary and files.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatSession {
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    pub messages: Vec<ChatMessage>,
    /// compressed text of the first `summarized` messages
    pub summary: String,
    pub summarized: usize,
}

impl Default for ChatSession {
    fn default() -> Self {
        let now = now_iso();
        Self { id: String::new(), title: String::new(), created_at: now.clone(), updated_at: now, messages: vec![], summary: String::new(), summarized: 0 }
    }
}

impl ChatSession {
    pub fn with_id(id: impl Into<String>) -> Self {
        Self { id: id.into(), ..Default::default() }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionInfo {
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    pub messages: usize,
}

impl From<&ChatSession> for SessionInfo {
    fn from(s: &ChatSession) -> Self {
        Self { id: s.id.clone(), title: s.title.clone(), created_at: s.created_at.clone(), updated_at: s.updated_at.clone(), messages: s.messages.len() }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct AskRequest {
    pub question: String,
    pub role: Option<String>,
    /// project threads: selected lesson ids (None = all)
    pub sources: Option<Vec<String>>,
    pub provider: Option<String>,
    /// attachment ids uploaded beforehand (this message)
    pub attachments: Vec<String>,
    /// None = the active session (created if there is none)
    pub session_id: Option<String>,
}

#[derive(Debug)]
pub enum Error {
    NotFound(String),
    Bad(String),
    Ai(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(m) | Self::Bad(m) | Self::Ai(m) => f.write_str(m),
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Bad(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn check_kind(kind: &str) -> Result<()> {
    if kind == "project" || kind == "lesson" { Ok(()) } else { Err(Error::NotFound(format!("unknown thread kind: {kind}"))) }
}

const ROLES: [&str; 6] = ["qa", "key_moments", "quiz", "pitfalls", "code_summary", "chapters"];

fn role_of(r: &Option<String>) -> String {
    r.as_deref().filter(|r| ROLES.contains(r)).unwrap_or("qa").to_string()
}

pub(crate) fn clen(s: &str) -> usize {
    s.chars().count()
}

pub(crate) fn head(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn ui_language() -> String {
    serde_json::to_value(store::get().ui_language).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_else(|| "en".into())
}

fn resolve_sources(kind: &str, thread_id: &str, requested: Option<&[String]>) -> Result<Vec<LessonFull>> {
    if kind == "lesson" {
        return Lessons::get_full(thread_id).map(|l| vec![l]).ok_or_else(|| Error::NotFound(tr!("lesson.not_found")));
    }
    let lessons = Lessons::all(Some(thread_id), None, None);
    let full: Vec<LessonFull> = lessons
        .iter()
        .filter(|l| requested.is_none_or(|r| r.contains(&l.id)))
        .filter_map(|l| Lessons::get_full(&l.id))
        .filter(|f| !f.segments.is_empty() || !f.plain_text.is_empty())
        .collect();
    if full.is_empty() {
        return Err(Error::Bad(tr!("assistant.no_sources")));
    }
    Ok(full)
}

static CITE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[\[([A-Za-z0-9_\-]+)@(\d{1,2}:\d{2}(?::\d{2})?)\]\]").unwrap());

fn clean_citations(text: &str, sources: &[LessonFull]) -> String {
    CITE.replace_all(text, |c: &regex::Captures| if sources.iter().any(|s| s.lesson.id == c[1]) { c[0].to_string() } else { String::new() }).into_owned()
}

fn provider_of(requested: Option<&str>) -> Result<Provider> {
    match requested.filter(|p| !p.is_empty()) {
        Some(p) => ai::parse_provider(p).map_err(Error::Bad),
        None => Ok(store::get().ai.assistant_provider),
    }
}

/// The session with its files and the context the next question would carry (no API call, no key needed).
pub fn thread(kind: &str, thread_id: &str, session_id: Option<&str>, provider: Option<&str>, sources: Option<&[String]>) -> Result<Value> {
    check_kind(kind)?;
    let (session, infos) = chats::get(kind, thread_id, session_id, false)?;
    let p = provider_of(provider)?;
    let usage = match resolve_sources(kind, thread_id, sources) {
        Ok(resolved) => {
            let window = context::window_for(p);
            Some(context::build(&context::Input { provider: p, window, vision: false, sources: &resolved, session: &session, role: "qa", multi: kind == "project", question: "", new_files: &[], ui_language: &ui_language() }).usage)
        }
        Err(_) => None,
    };
    let files = chats::session_files(&session);
    Ok(json!({ "kind": kind, "id": thread_id, "session": session, "sessions": infos, "files": files, "context": usage }))
}

struct Question {
    kind: String,
    thread_id: String,
    req: AskRequest,
    sources: Vec<LessonFull>,
    question: String,
    provider: Provider,
    session: ChatSession,
}

/// Everything that can refuse the question before the model is asked (no sources, no key, empty question).
fn prepare(kind: &str, thread_id: &str, req: AskRequest) -> Result<Question> {
    check_kind(kind)?;
    let sources = resolve_sources(kind, thread_id, req.sources.as_deref())?;
    let role = role_of(&req.role);
    let question = if req.question.trim().is_empty() { prompts::default_question(&role, &ui_language()) } else { req.question.trim().to_string() };
    if question.is_empty() {
        return Err(Error::Bad(tr!("assistant.empty_question")));
    }
    let provider = provider_of(req.provider.as_deref())?;
    ai::get(provider, None).map_err(Error::Bad)?; // a missing key refuses here, not halfway
    let (session, _) = chats::get(kind, thread_id, req.session_id.as_deref(), true)?;
    Ok(Question { kind: kind.into(), thread_id: thread_id.into(), req, sources, question, provider, session })
}

fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..10].to_string()
}

/// Ask the model (pieces go to on_piece as it writes), clean the answer, save both messages, return the thread.
fn answer(q: Question, on_piece: &mut dyn FnMut(&str)) -> Result<Value> {
    let Question { kind, thread_id, req, sources, question, provider, mut session } = q;
    let chat = ai::get(provider, None).map_err(Error::Bad)?;
    let window = context::window_for(provider);
    if context::needs_compaction(&session, window) {
        context::compact(chat.as_ref(), &mut session, window, None).map_err(|e| Error::Ai(tr!("ai.error", error = e)))?;
    }
    // this question's files: new uploads, or files of this session attached again (another session's are not found)
    let new_files: Vec<Attachment> = req.attachments.iter().filter_map(|i| attachments::get(i, &session.id).ok().flatten()).collect();
    let multi = kind == "project";
    let role = role_of(&req.role);
    let request = context::build(&context::Input {
        provider,
        window,
        vision: ai::info(provider).can_see_images,
        sources: &sources,
        session: &session,
        role: &role,
        multi,
        question: &question,
        new_files: &new_files,
        ui_language: &ui_language(),
    });
    let mut text = String::new();
    chat.stream_chat(&request.messages, &request.system, 0.2, &request.images, &mut |p| {
        text.push_str(p);
        on_piece(p);
    })
    .map_err(|e| Error::Ai(tr!("ai.error", error = e)))?;
    let answer = strip_emoji(&text).trim().to_string();
    let duration = sources[0].lesson.clean_duration_sec;
    let answer = if multi { clean_citations(&answer, &sources) } else { normalize_timecodes(&answer, (duration > 0.0).then_some(duration)) };

    let source_ids: Vec<String> = sources.iter().map(|s| s.lesson.id.clone()).collect();
    let adopted: Vec<Attachment> = new_files.into_iter().map(|a| attachments::adopt(a, &session.id)).collect::<std::io::Result<_>>()?;
    session.messages.push(ChatMessage { id: new_id(), role: "user".into(), content: question, sources: source_ids.clone(), attachments: adopted, assistant_role: role.clone(), ..Default::default() });
    session.messages.push(ChatMessage {
        id: new_id(),
        role: "assistant".into(),
        content: if answer.is_empty() { tr!("assistant.empty_answer") } else { answer },
        sources: source_ids,
        assistant_role: role,
        provider: Some(provider.as_str().into()),
        model: Some(chat.model().to_string()),
        ..Default::default()
    });
    // past the line after this answer: fold now, so the next question (and the meter) start below it
    if context::needs_compaction(&session, window)
        && let Err(e) = context::compact(chat.as_ref(), &mut session, window, None) {
            tracing::warn!("Compaction after the answer failed: {e}");
        }
    let saved = chats::save(&kind, &thread_id, session)?;
    thread(&kind, &thread_id, Some(&saved.id), Some(provider.as_str()), req.sources.as_deref())
}

/// The whole answer at once (no streaming).
pub fn ask(kind: &str, thread_id: &str, req: AskRequest) -> Result<Value> {
    answer(prepare(kind, thread_id, req)?, &mut |_| {})
}

/// Refuses at once like ask(); then runs the answer on a thread of its own and sends
/// {"type": "delta", "text"} while the model writes, and one {"type": "done", "thread"} or {"type": "error", "detail"}.
pub fn ask_events(kind: &str, thread_id: &str, req: AskRequest, send: impl Fn(Value) + Send + 'static) -> Result<()> {
    let q = prepare(kind, thread_id, req)?;
    std::thread::Builder::new()
        .name("assistant-answer".into())
        .spawn(move || {
            let result = answer(q, &mut |p| send(json!({ "type": "delta", "text": p })));
            match result {
                Ok(t) => send(json!({ "type": "done", "thread": t })),
                Err(e) => {
                    tracing::warn!("Assistant answer failed: {e}");
                    let detail = match e {
                        Error::Ai(m) => m,
                        other => tr!("ai.error", error = other),
                    };
                    send(json!({ "type": "error", "detail": detail }))
                }
            }
        })
        .map_err(|e| Error::Bad(e.to_string()))?;
    Ok(())
}

/// Fold the session down to its last two messages now (the button).
pub fn compact(kind: &str, thread_id: &str, session_id: &str, provider: Option<&str>, sources: Option<&[String]>) -> Result<Value> {
    check_kind(kind)?;
    let p = provider_of(provider)?;
    let chat = ai::get(p, None).map_err(Error::Bad)?;
    let (mut session, _) = chats::get(kind, thread_id, Some(session_id), false)?;
    context::compact(chat.as_ref(), &mut session, context::window_for(p), Some(2)).map_err(|e| Error::Ai(tr!("ai.error", error = e)))?;
    chats::save(kind, thread_id, session)?;
    thread(kind, thread_id, Some(session_id), Some(p.as_str()), sources)
}
