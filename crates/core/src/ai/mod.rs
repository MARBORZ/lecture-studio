//! The AI layer: providers carry text (chat, streamed chat), the audit algorithm and the prompts are written once here.
//!
//!   providers/  transport only: Claude (API key), ChatGPT, DeepSeek (OpenAI protocol), Gemini (REST + Files API),
//!               a local server (Ollama / LM Studio), and the user's own signed-in `claude` (rule 9)
//!   prompts     every prompt text; the editable blocks come from Settings → Instructions
//!   audit       short transcript in one request, a long one in parts + a merge
//!   retry       overloads, rate limits and dropped connections are retried with growing pauses

pub mod audit;
pub mod output;
mod prompt_texts;
pub mod prompts;
pub mod providers;
pub mod retry;

use std::fmt;

use serde_json::{Value, json};

use crate::settings::{self, Provider, store};
use crate::tr;

/// The assistant's window is set in tokens; our budget counts characters at a deliberately low ~3 per token.
pub const CHARS_PER_TOKEN: i64 = 3;
pub const MIN_CONTEXT_TOKENS: i64 = 8_000;

#[derive(Debug, Clone)]
pub enum AiError {
    /// The provider answered with an HTTP error.
    Http { status: u16, message: String },
    /// The request did not reach the provider or the answer broke off.
    Network(String),
    /// Retries ran out (or a local server is down); the message is for the user.
    Unavailable(String),
    Cancelled,
    Other(String),
}

impl fmt::Display for AiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http { status, message } => write!(f, "{status}: {message}"),
            Self::Network(m) | Self::Unavailable(m) | Self::Other(m) => f.write_str(m),
            Self::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl std::error::Error for AiError {}

impl From<reqwest::Error> for AiError {
    fn from(e: reqwest::Error) -> Self {
        if let Some(status) = e.status() {
            return Self::Http { status: status.as_u16(), message: e.to_string() };
        }
        if e.is_timeout() || e.is_connect() || e.is_request() || e.is_body() || e.is_decode() {
            return Self::Network(e.to_string());
        }
        Self::Other(e.to_string())
    }
}

impl From<std::io::Error> for AiError {
    fn from(e: std::io::Error) -> Self {
        Self::Network(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, AiError>;

#[derive(Debug, Clone)]
pub struct Msg {
    pub role: String,
    pub content: String,
}

impl Msg {
    pub fn user(content: impl Into<String>) -> Self {
        Self { role: "user".into(), content: content.into() }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self { role: "assistant".into(), content: content.into() }
    }
}

#[derive(Debug, Clone)]
pub struct Image {
    pub data: Vec<u8>,
    pub mime: String,
}

/// What Settings shows for a provider and what the code checks against.
pub struct Info {
    pub category: &'static str,
    pub default_model: &'static str,
    pub supported_models: &'static [&'static str],
    pub can_transcribe_audio: bool,
    pub can_see_images: bool,
    pub can_watch_video: bool,
    pub max_context_tokens: i64,
    pub default_context_tokens: i64,
}

pub fn info(p: Provider) -> &'static Info {
    use providers::*;
    match p {
        Provider::Anthropic => &anthropic::INFO,
        Provider::ClaudeCode => &claude_code::INFO,
        Provider::Deepseek => &openai_compat::DEEPSEEK,
        Provider::Gemini => &gemini::INFO,
        Provider::Local => &local::INFO,
        Provider::Openai => &openai_compat::OPENAI,
    }
}

/// Transport: a chat in, the answer out (whole or in pieces).
pub trait Chat: Send + Sync {
    fn provider(&self) -> Provider;
    fn model(&self) -> &str;

    /// messages: {role: user|assistant, content}; images go with the last user message (ignored without vision).
    fn chat(&self, messages: &[Msg], system: &str, temperature: f64, images: &[Image]) -> Result<String>;

    /// The answer as the model writes it. A transport without streaming gives the whole answer as one piece.
    fn stream_chat(&self, messages: &[Msg], system: &str, temperature: f64, images: &[Image], on_piece: &mut dyn FnMut(&str)) -> Result<()> {
        let text = self.chat(messages, system, temperature, images)?;
        on_piece(&text);
        Ok(())
    }

    fn generate_text(&self, prompt: &str, system: &str) -> Result<String> {
        self.chat(&[Msg::user(prompt)], system, 0.2, &[])
    }

    /// The window an audit request must fit (a local model's small one); None = parts of audit::CHUNK_CHARS fit.
    fn audit_window_tokens(&self) -> Option<i64> {
        None
    }
}

pub fn parse_provider(name: &str) -> std::result::Result<Provider, String> {
    serde_json::from_value(json!(name)).map_err(|_| tr!("ai.unknown_provider", provider = name))
}

/// Provider + key + model from settings, in one place.
pub fn get(p: Provider, model: Option<&str>) -> std::result::Result<Box<dyn Chat>, String> {
    let s = store::get();
    let model = model.filter(|m| !m.is_empty()).map(str::to_string).unwrap_or_else(|| {
        let m = s.ai.model(p);
        if m.is_empty() { info(p).default_model.to_string() } else { m.to_string() }
    });
    Ok(match p {
        Provider::Local => {
            if model.is_empty() {
                return Err(tr!("ai.local_no_model"));
            }
            Box::new(providers::local::Local::new(&s.ai.local_base_url, model, context_tokens(p), s.ai.local_thinking))
        }
        Provider::ClaudeCode => Box::new(providers::claude_code::ClaudeCode { model }),
        _ => {
            let key = settings::api_key(&s, p);
            if key.is_empty() {
                return Err(tr!("ai.no_key", provider = p.as_str()));
            }
            match p {
                Provider::Anthropic => Box::new(providers::anthropic::Anthropic { key, model }),
                Provider::Gemini => Box::new(providers::gemini::Gemini { key, model }),
                Provider::Openai => Box::new(providers::openai_compat::Compat::openai(key, model)),
                _ => Box::new(providers::openai_compat::Compat::deepseek(key, model)),
            }
        }
    })
}

/// Ready to be asked: a key for a cloud provider, a chosen model for the local one, a signed-in `claude`.
pub fn configured(p: Provider) -> bool {
    match p {
        Provider::Local => !store::get().ai.local_model.is_empty(),
        Provider::ClaudeCode => crate::claude::signed_in(),
        _ => !settings::api_key(&store::get(), p).is_empty(),
    }
}

/// What to tell the user when configured() is false.
pub fn not_configured(p: Provider) -> String {
    match p {
        Provider::ClaudeCode if crate::claude::claude_bin().is_some() => tr!("ai.claude_code_login"),
        Provider::ClaudeCode => tr!("ai.claude_code_missing"),
        Provider::Local => tr!("ai.local_no_model"),
        _ => tr!("ai.no_key", provider = p.as_str()),
    }
}

/// The models offered in Settings: ChatGPT's come from the account, the rest are fixed lists.
pub fn models(p: Provider) -> Vec<String> {
    if p == Provider::Openai {
        let key = settings::api_key(&store::get(), p);
        if !key.is_empty() {
            return providers::openai_compat::list_models(&key);
        }
    }
    info(p).supported_models.iter().map(|m| m.to_string()).collect()
}

/// GET /api/settings/providers. The six are asked at once (the `claude` sign-in check and the account's model list
/// take a moment each).
pub fn providers_view() -> Value {
    let rows: Vec<(Provider, Vec<String>, bool)> = std::thread::scope(|scope| {
        let handles: Vec<_> = Provider::ALL.iter().map(|&p| scope.spawn(move || (p, models(p), configured(p)))).collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let mut out = serde_json::Map::new();
    for (p, models, configured) in rows {
        let i = info(p);
        out.insert(
            p.as_str().into(),
            json!({
                "category": i.category, "default_model": i.default_model, "supported_models": models,
                "can_transcribe_audio": i.can_transcribe_audio, "configured": configured,
                "min_context_tokens": MIN_CONTEXT_TOKENS, "max_context_tokens": i.max_context_tokens,
                "default_context_tokens": i.default_context_tokens, "chars_per_token": CHARS_PER_TOKEN,
            }),
        );
    }
    Value::Object(out)
}

/// The assistant's window for this provider: the setting, else the default; a hand-edited value is clamped.
pub fn context_tokens(p: Provider) -> i64 {
    let i = info(p);
    let tokens = store::get().ai.context_tokens.get(&p).copied().unwrap_or(i.default_context_tokens);
    tokens.clamp(MIN_CONTEXT_TOKENS, i.max_context_tokens)
}

/// Settings patch: each window within MIN_CONTEXT_TOKENS..the model's limit (null = back to the default).
pub fn check_context_tokens(values: &serde_json::Map<String, Value>) -> std::result::Result<(), String> {
    for (name, tokens) in values {
        let p = parse_provider(name)?;
        let Some(t) = tokens.as_i64() else { continue };
        let max = info(p).max_context_tokens;
        if !(MIN_CONTEXT_TOKENS..=max).contains(&t) {
            let fmt = |v: i64| {
                let s = v.to_string();
                let mut out = String::new();
                for (i, c) in s.chars().enumerate() {
                    if i > 0 && (s.len() - i).is_multiple_of(3) {
                        out.push(' ');
                    }
                    out.push(c);
                }
                out
            };
            return Err(tr!("ai.window_range", provider = name, min = fmt(MIN_CONTEXT_TOKENS), max = fmt(max)));
        }
    }
    Ok(())
}

/// Shared HTTP client for the cloud: long answers take minutes.
pub(crate) fn http(timeout_secs: u64) -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .connect_timeout(std::time::Duration::from_secs(15))
        .build()
        .expect("http client")
}

/// An error answer as AiError::Http with the provider's label and the start of its body.
pub(crate) fn check(resp: reqwest::blocking::Response, label: &str) -> Result<reqwest::blocking::Response> {
    let status = resp.status();
    if status.is_client_error() || status.is_server_error() {
        let body = resp.text().unwrap_or_default();
        return Err(AiError::Http { status: status.as_u16(), message: format!("{label}: {}", body.chars().take(300).collect::<String>()) });
    }
    Ok(resp)
}

/// Lines of a streamed body (server-sent events or JSON lines).
pub(crate) fn lines(resp: reqwest::blocking::Response) -> impl Iterator<Item = Result<String>> {
    use std::io::BufRead;
    std::io::BufReader::new(resp).lines().map(|l| l.map_err(AiError::from))
}

/// Run `n` independent requests on up to `workers` threads, results in order. The requests run on threads of their
/// own and the caller only waits for them: a cancel (polled here every quarter second) returns at once, and a
/// request still in flight is left to finish in the background, its answer dropped. The first error stops taking new
/// work and is returned. `on_done(k)` runs on the caller's thread after each finished request, for progress.
pub fn parallel<T: Send + 'static>(
    n: usize,
    workers: usize,
    cancelled: &dyn Fn() -> bool,
    on_done: &mut dyn FnMut(usize),
    task: impl Fn(usize, &dyn Fn() -> bool) -> Result<T> + Send + Sync + 'static,
) -> Result<Vec<T>> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let task = Arc::new(task);
    let next = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel::<(usize, Result<T>)>();
    for _ in 0..workers.clamp(1, n.max(1)) {
        let (tx, next, stop, task) = (tx.clone(), next.clone(), stop.clone(), task.clone());
        std::thread::spawn(move || {
            let is_stopped = || stop.load(Ordering::SeqCst);
            while !is_stopped() {
                let i = next.fetch_add(1, Ordering::SeqCst);
                if i >= n {
                    break;
                }
                let r = task(i, &is_stopped);
                if tx.send((i, r)).is_err() {
                    break;
                }
            }
        });
    }
    drop(tx);
    let mut slots: Vec<Option<T>> = (0..n).map(|_| None).collect();
    let mut done = 0;
    while done < n {
        if cancelled() {
            stop.store(true, Ordering::SeqCst);
            return Err(AiError::Cancelled);
        }
        match rx.recv_timeout(std::time::Duration::from_millis(250)) {
            Ok((i, Ok(v))) => {
                slots[i] = Some(v);
                done += 1;
                on_done(done);
            }
            Ok((_, Err(e))) => {
                stop.store(true, Ordering::SeqCst);
                return Err(e);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err(AiError::Other("request thread ended".into())),
        }
    }
    Ok(slots.into_iter().map(|s| s.expect("every request finished")).collect())
}

/// A request on its own thread, cancellable at once (see `parallel`).
pub fn cancellable<T: Send + 'static>(cancelled: &dyn Fn() -> bool, task: impl Fn() -> Result<T> + Send + Sync + 'static) -> Result<T> {
    Ok(parallel(1, 1, cancelled, &mut |_| {}, move |_, _| task())?.remove(0))
}

/// How many requests of one job may run at once: cloud APIs take several; a local model answers one at a time.
pub fn workers_for(p: Provider) -> usize {
    if p == Provider::Local { 1 } else { 4 }
}

#[cfg(test)]
mod parallel_tests {
    use super::{AiError, parallel};
    use std::time::{Duration, Instant};

    #[test]
    fn keeps_order_and_runs_at_once() {
        let t = Instant::now();
        let mut seen = 0;
        let out = parallel(4, 4, &|| false, &mut |k| seen = k, |i, _| {
            std::thread::sleep(Duration::from_millis(300 - 50 * i as u64));
            Ok(i * 10)
        })
        .unwrap();
        assert_eq!(out, vec![0, 10, 20, 30]);
        assert_eq!(seen, 4);
        assert!(t.elapsed() < Duration::from_millis(600), "the requests did not overlap");
    }

    #[test]
    fn first_error_wins() {
        let r = parallel(3, 1, &|| false, &mut |_| {}, |i, _| if i == 1 { Err(AiError::Other("boom".into())) } else { Ok(i) });
        assert!(matches!(r, Err(AiError::Other(m)) if m == "boom"));
    }

    #[test]
    fn cancel_returns_without_waiting() {
        let t = Instant::now();
        let r = parallel(1, 1, &|| t.elapsed() > Duration::from_millis(200), &mut |_| {}, |_, _| {
            std::thread::sleep(Duration::from_secs(5));
            Ok(())
        });
        assert!(matches!(r, Err(AiError::Cancelled)));
        assert!(t.elapsed() < Duration::from_secs(1));
    }
}
