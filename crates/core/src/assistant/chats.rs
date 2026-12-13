//! Assistant chat sessions. Each session is a folder of its own, <data_dir>/sessions/<session id>/:
//!
//! ```text
//! context/session.json    everything written in the session and the thread it belongs to
//! local_session_src/      its files (attachments.rs)
//! ```
//!
//! notebook_db.json keeps only the index: threads["<kind>:<id>"] = {"active": "<session id>", "sessions": [...]}.
//! Older databases kept the sessions inside the index (or a list of messages per thread): read as they are, and
//! moved out on the next write.

use std::path::PathBuf;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{Attachment, ChatMessage, ChatSession, Error, Result, SessionInfo, attachments};
use crate::fs::{now_iso, read_json, write_json};
use crate::settings::store;
use crate::storage::LibraryDb;
use crate::tr;

const TITLE_MAX: usize = 60;
static SESSION_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^ses_[0-9a-f]{8}$").unwrap());

pub fn valid_id(id: &str) -> bool {
    SESSION_ID.is_match(id)
}

fn key(kind: &str, thread_id: &str) -> String {
    format!("{kind}:{thread_id}")
}

fn new_id() -> String {
    format!("ses_{}", &uuid::Uuid::new_v4().simple().to_string()[..8])
}

/// The id of a thread's first, not yet saved session: the same on every read, so a file pasted before the first
/// question lands in the folder of the session that question goes into.
fn first_id(key: &str) -> String {
    format!("ses_{}", &hex::encode(Sha256::digest(key.as_bytes()))[..8])
}

fn title_from(messages: &[ChatMessage]) -> String {
    messages
        .iter()
        .find(|m| m.role == "user" && !m.content.trim().is_empty())
        .map(|m| {
            let line = m.content.split_whitespace().collect::<Vec<_>>().join(" ");
            if line.chars().count() <= TITLE_MAX { line } else { format!("{}…", line.chars().take(TITLE_MAX - 1).collect::<String>().trim_end()) }
        })
        .unwrap_or_default()
}

pub fn folder(session_id: &str) -> Result<PathBuf> {
    if !valid_id(session_id) {
        return Err(Error::NotFound(tr!("chat.session_not_found")));
    }
    Ok(store::paths().sessions().join(session_id))
}

fn context_file(session_id: &str) -> Result<PathBuf> {
    Ok(folder(session_id)?.join("context").join("session.json"))
}

fn read_session(session_id: &str) -> Option<ChatSession> {
    read_json(&context_file(session_id).ok()?)
}

fn write_session(key: &str, s: &ChatSession) -> Result<()> {
    let mut v = json!({ "thread": key });
    for (k, val) in serde_json::to_value(s).unwrap().as_object().unwrap() {
        v[k] = val.clone();
    }
    write_json(&context_file(&s.id)?, &v)?;
    Ok(())
}

/// Index value -> (active, sessions).
fn sessions_of(raw: Option<&Value>) -> (Option<String>, Vec<ChatSession>) {
    match raw {
        Some(Value::Array(msgs)) if !msgs.is_empty() => {
            let messages: Vec<ChatMessage> = msgs.iter().filter_map(|m| serde_json::from_value(m.clone()).ok()).collect();
            let mut s = ChatSession::with_id(new_id());
            s.title = title_from(&messages);
            if let (Some(a), Some(b)) = (messages.first(), messages.last()) {
                s.created_at = a.created_at.clone();
                s.updated_at = b.created_at.clone();
            }
            s.messages = messages;
            (Some(s.id.clone()), vec![s])
        }
        Some(Value::Object(o)) => {
            let active = o.get("active").and_then(|v| v.as_str()).map(String::from);
            let sessions = o
                .get("sessions")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .filter_map(|e| match e {
                    Value::String(id) => read_session(id),
                    Value::Object(_) => serde_json::from_value(e.clone()).ok(),
                    _ => None,
                })
                .collect();
            (active, sessions)
        }
        _ => (None, vec![]),
    }
}

/// Every file of the session (its folder), oldest first: what can be attached again.
pub fn session_files(session: &ChatSession) -> Vec<Attachment> {
    attachments::of_session(&session.id)
}

pub fn load(kind: &str, thread_id: &str) -> (Option<String>, Vec<ChatSession>) {
    let db = LibraryDb::read();
    sessions_of(db.get("threads").and_then(|t| t.get(key(kind, thread_id))))
}

/// The requested session (or the active one; an empty unsaved one if the thread has none) + the list, newest first.
/// create_missing: an unknown id is a new session the UI showed before it was saved (the first question goes into it).
pub fn get(kind: &str, thread_id: &str, session_id: Option<&str>, create_missing: bool) -> Result<(ChatSession, Vec<SessionInfo>)> {
    let (active, sessions) = load(kind, thread_id);
    let session_id = session_id.filter(|s| !s.is_empty());
    let wanted = session_id.map(String::from).or(active);
    let mut current = sessions.iter().find(|s| Some(&s.id) == wanted.as_ref()).cloned();
    if current.is_none() && session_id.is_none() {
        current = sessions.last().cloned();
    }
    if let (Some(id), None) = (session_id, &current) {
        if !create_missing || !valid_id(id) {
            return Err(Error::NotFound(tr!("chat.session_not_found")));
        }
        current = Some(ChatSession::with_id(id));
    }
    let mut infos: Vec<SessionInfo> = sessions.iter().map(SessionInfo::from).collect();
    infos.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok((current.unwrap_or_else(|| ChatSession::with_id(first_id(&key(kind, thread_id)))), infos))
}

/// Read the thread, let `f` change it, write every session's context and the index back. A session that is gone
/// loses its folder (context and files).
fn mutate<T>(kind: &str, thread_id: &str, f: impl FnOnce(&mut Option<String>, &mut Vec<ChatSession>) -> Result<T>) -> Result<T> {
    let k = key(kind, thread_id);
    let mut gone: Vec<String> = Vec::new();
    let result = LibraryDb::tx(|db| -> Result<T> {
        let threads = db.entry("threads").or_insert_with(|| json!({}));
        let (mut active, mut sessions) = sessions_of(threads.get(&k));
        let before: Vec<String> = sessions.iter().map(|s| s.id.clone()).collect();
        let out = f(&mut active, &mut sessions)?;
        for s in &sessions {
            write_session(&k, s)?;
        }
        let threads = threads.as_object_mut().unwrap();
        if sessions.is_empty() {
            threads.remove(&k);
        } else {
            threads.insert(k.clone(), json!({ "active": active, "sessions": sessions.iter().map(|s| s.id.clone()).collect::<Vec<_>>() }));
        }
        gone = before.into_iter().filter(|id| !sessions.iter().any(|s| &s.id == id)).collect();
        Ok(out)
    })??;
    for id in gone {
        if let Ok(f) = folder(&id) {
            let _ = std::fs::remove_dir_all(f);
        }
    }
    Ok(result)
}

pub fn create(kind: &str, thread_id: &str) -> Result<ChatSession> {
    mutate(kind, thread_id, |active, sessions| {
        // an untouched empty session is reused instead of piling up blanks
        if let Some(blank) = sessions.iter().find(|s| s.messages.is_empty()) {
            *active = Some(blank.id.clone());
            return Ok(blank.clone());
        }
        let s = ChatSession::with_id(new_id());
        *active = Some(s.id.clone());
        sessions.push(s.clone());
        Ok(s)
    })
}

pub fn activate(kind: &str, thread_id: &str, session_id: &str) -> Result<()> {
    mutate(kind, thread_id, |active, sessions| {
        if !sessions.iter().any(|s| s.id == session_id) {
            return Err(Error::NotFound(tr!("chat.session_not_found")));
        }
        *active = Some(session_id.to_string());
        Ok(())
    })
}

/// Insert or replace by id; it becomes the active session. The title comes from the first question.
pub fn save(kind: &str, thread_id: &str, mut session: ChatSession) -> Result<ChatSession> {
    session.updated_at = now_iso();
    if session.title.is_empty() {
        session.title = title_from(&session.messages);
    }
    mutate(kind, thread_id, move |active, sessions| {
        match sessions.iter().position(|s| s.id == session.id) {
            Some(i) => sessions[i] = session.clone(),
            None => sessions.push(session.clone()),
        }
        *active = Some(session.id.clone());
        Ok(session)
    })
}

pub fn patch(kind: &str, thread_id: &str, session_id: &str, title: Option<String>) -> Result<()> {
    mutate(kind, thread_id, |_, sessions| {
        let s = sessions.iter_mut().find(|s| s.id == session_id).ok_or_else(|| Error::NotFound(tr!("chat.session_not_found")))?;
        if let Some(t) = title {
            s.title = t.trim().to_string();
        }
        Ok(())
    })
}

/// Empty one session: history, summary and its files (the whole context the model gets from it).
pub fn clear(kind: &str, thread_id: &str, session_id: &str) -> Result<()> {
    mutate(kind, thread_id, |_, sessions| {
        let s = sessions.iter_mut().find(|s| s.id == session_id).ok_or_else(|| Error::NotFound(tr!("chat.session_not_found")))?;
        s.messages.clear();
        s.summary.clear();
        s.summarized = 0;
        s.updated_at = now_iso();
        Ok(())
    })?;
    let _ = std::fs::remove_dir_all(attachments::session_files_dir(session_id)?);
    Ok(())
}

pub fn delete(kind: &str, thread_id: &str, session_id: &str) -> Result<()> {
    mutate(kind, thread_id, |active, sessions| {
        let i = sessions.iter().position(|s| s.id == session_id).ok_or_else(|| Error::NotFound(tr!("chat.session_not_found")))?;
        sessions.remove(i);
        if active.as_deref() == Some(session_id) {
            *active = sessions.iter().max_by(|a, b| a.updated_at.cmp(&b.updated_at)).map(|s| s.id.clone());
        }
        Ok(())
    })
}

pub fn delete_all(kind: &str, thread_id: &str) -> Result<()> {
    mutate(kind, thread_id, |_, sessions| {
        sessions.clear();
        Ok(())
    })
}

/// A file added to the session but never sent (its chip removed from the draft). Sent files stay with the history.
pub fn remove_file(session_id: &str, att_id: &str) -> Result<()> {
    let Some(att) = attachments::get(att_id, session_id)? else { return Ok(()) };
    if read_session(session_id).is_some_and(|s| s.messages.iter().any(|m| m.attachments.iter().any(|a| a.id == att_id))) {
        return Ok(());
    }
    attachments::remove(&att);
    Ok(())
}
