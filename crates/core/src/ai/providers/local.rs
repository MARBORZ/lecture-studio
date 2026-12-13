//! A local model: Ollama or LM Studio (or any OpenAI-compatible server) on this computer. No key, nothing leaves the
//! machine. Ollama chat goes through its own /api/chat (only there can a request set the context window, num_ctx);
//! other servers through /v1/chat/completions. A server that does not answer fails at once.

use std::sync::{LazyLock, OnceLock};
use std::time::Duration;

use regex::Regex;
use serde_json::{Value, json};

use super::sse_deltas;
use crate::ai::retry::{stream_with_retry, with_retry};
use crate::ai::{AiError, Chat, Image, Info, Msg, Result, lines};
use crate::settings::Provider;
use crate::tr;

pub const DEFAULT_URL: &str = "http://127.0.0.1:11434/v1";

pub static INFO: Info = Info {
    category: "local",
    default_model: "",
    supported_models: &[],
    can_transcribe_audio: false,
    can_see_images: false,
    can_watch_video: false,
    max_context_tokens: 1_048_576,
    default_context_tokens: 8_000,
};

static THINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<think>.*?</think>\s*").unwrap());

fn client(timeout: u64, connect: u64) -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder().timeout(Duration::from_secs(timeout)).connect_timeout(Duration::from_secs(connect)).build().unwrap()
}

/// http://host:port without /v1.
pub fn root(base_url: &str) -> String {
    let b = base_url.trim().trim_end_matches('/');
    b.strip_suffix("/v1").unwrap_or(b).to_string()
}

fn is_ollama(c: &reqwest::blocking::Client, base: &str) -> bool {
    c.get(format!("{base}/api/version")).send().ok().filter(|r| r.status().is_success()).and_then(|r| r.json::<Value>().ok()).is_some_and(|v| v.get("version").is_some())
}

/// What is running at base_url: Ollama or another OpenAI-compatible server, and its models. Never fails.
pub fn inspect(base_url: &str) -> Value {
    let url = { let u = base_url.trim().trim_end_matches('/'); if u.is_empty() { DEFAULT_URL.to_string() } else { u.to_string() } };
    let base = root(&url);
    let c = client(5, 3);
    let result = (|| -> std::result::Result<Value, reqwest::Error> {
        if is_ollama(&c, &base) {
            let tags: Value = c.get(format!("{base}/api/tags")).send()?.error_for_status()?.json()?;
            let models: Vec<Value> = tags["models"].as_array().into_iter().flatten().filter_map(|m| m["name"].as_str()).map(|n| {
                let ctx = c.post(format!("{base}/api/show")).json(&json!({ "model": n })).send().ok().and_then(|r| r.json::<Value>().ok()).and_then(|v| {
                    v["model_info"].as_object().and_then(|o| o.iter().find(|(k, _)| k.ends_with(".context_length")).and_then(|(_, v)| v.as_i64()))
                });
                json!({ "id": n, "context_tokens": ctx })
            }).collect();
            return Ok(json!({ "ok": true, "kind": "ollama", "base_url": url, "models": models, "error": "" }));
        }
        let data: Value = c.get(format!("{url}/models")).send()?.error_for_status()?.json()?;
        let limits: Value = c.get(format!("{base}/api/v0/models")).send().ok().and_then(|r| r.json().ok()).unwrap_or(Value::Null);
        let limit_of = |id: &str| limits["data"].as_array().and_then(|a| a.iter().find(|m| m["id"] == id)).and_then(|m| m["max_context_length"].as_i64());
        let models: Vec<Value> = data["data"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str()).map(|i| json!({ "id": i, "context_tokens": limit_of(i) })).collect();
        Ok(json!({ "ok": true, "kind": "openai", "base_url": url, "models": models, "error": "" }))
    })();
    result.unwrap_or_else(|e| {
        let error = if e.is_connect() { tr!("ai.local_down", url = url) } else { tr!("ai.local_bad_server", url = url, error = e.to_string().chars().take(200).collect::<String>()) };
        json!({ "ok": false, "kind": "", "base_url": url, "models": [], "error": error })
    })
}

pub struct Local {
    base_url: String,
    model: String,
    context_tokens: i64,
    /// reasoning models think before answering unless told not to (Ollama "think": false, others "reasoning_effort")
    thinking: bool,
    ollama: OnceLock<bool>,
}

impl Local {
    pub fn new(base_url: &str, model: String, context_tokens: i64, thinking: bool) -> Self {
        let b = base_url.trim().trim_end_matches('/');
        Self { base_url: if b.is_empty() { DEFAULT_URL.into() } else { b.into() }, model, context_tokens, thinking, ollama: OnceLock::new() }
    }

    fn is_ollama(&self, c: &reqwest::blocking::Client) -> bool {
        *self.ollama.get_or_init(|| is_ollama(c, &root(&self.base_url)))
    }

    /// URL, payload, and this server's "do not think" switch.
    fn request(&self, c: &reqwest::blocking::Client, msgs: &[Value], temperature: f64, stream: bool) -> (String, Value, Value) {
        if self.is_ollama(c) {
            let p = json!({ "model": self.model, "messages": msgs, "stream": stream, "options": { "temperature": temperature, "num_ctx": self.context_tokens } });
            return (format!("{}/api/chat", root(&self.base_url)), p, json!({ "think": false }));
        }
        let mut p = json!({ "model": self.model, "messages": msgs, "temperature": temperature });
        if stream {
            p["stream"] = json!(true);
        }
        (format!("{}/chat/completions", self.base_url), p, json!({ "reasoning_effort": "none" }))
    }

    fn msgs(messages: &[Msg], system: &str) -> Vec<Value> {
        let mut out = Vec::new();
        if !system.is_empty() {
            out.push(json!({ "role": "system", "content": system }));
        }
        out.extend(messages.iter().map(|m| json!({ "role": m.role, "content": m.content })));
        out
    }

    fn quiet(payload: &Value, switch: &Value) -> Value {
        let mut p = payload.clone();
        for (k, v) in switch.as_object().unwrap() {
            p[k] = v.clone();
        }
        p
    }

    fn send(&self, c: &reqwest::blocking::Client, url: &str, body: &Value) -> Result<reqwest::blocking::Response> {
        c.post(url).json(body).send().map_err(|e| if e.is_connect() { AiError::Unavailable(tr!("ai.local_down", url = self.base_url)) } else { AiError::from(e) })
    }

    fn error(&self, resp: reqwest::blocking::Response) -> AiError {
        let status = resp.status().as_u16();
        let body = resp.text().unwrap_or_default();
        AiError::Http { status, message: tr!("ai.local_error", model = self.model, error = body.chars().take(300).collect::<String>()) }
    }
}

impl Chat for Local {
    fn provider(&self) -> Provider {
        Provider::Local
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn audit_window_tokens(&self) -> Option<i64> {
        Some(self.context_tokens)
    }

    fn chat(&self, messages: &[Msg], system: &str, temperature: f64, _images: &[Image]) -> Result<String> {
        let msgs = Self::msgs(messages, system);
        with_retry(&tr!("ai.local_name"), &|| false, || {
            let c = client(1800, 5);
            let (url, payload, switch) = self.request(&c, &msgs, temperature, false);
            let mut resp = self.send(&c, &url, &if self.thinking { payload.clone() } else { Self::quiet(&payload, &switch) })?;
            if !self.thinking && resp.status().as_u16() == 400 {
                resp = self.send(&c, &url, &payload)?; // this model or server does not take the switch
            }
            if !resp.status().is_success() {
                return Err(self.error(resp));
            }
            let data: Value = resp.json()?;
            let text = if self.is_ollama(&c) { data["message"]["content"].as_str() } else { data.pointer("/choices/0/message/content").and_then(|v| v.as_str()) };
            Ok(THINK.replace_all(text.unwrap_or(""), "").trim().to_string())
        })
    }

    fn stream_chat(&self, messages: &[Msg], system: &str, temperature: f64, _images: &[Image], on_piece: &mut dyn FnMut(&str)) -> Result<()> {
        let msgs = Self::msgs(messages, system);
        stream_with_retry(
            &tr!("ai.local_name"),
            |emit| {
                let c = client(1800, 5);
                let (url, payload, switch) = self.request(&c, &msgs, temperature, true);
                let bodies = if self.thinking { vec![payload.clone()] } else { vec![Self::quiet(&payload, &switch), payload.clone()] };
                let last = bodies.len() - 1;
                for (i, body) in bodies.iter().enumerate() {
                    let resp = self.send(&c, &url, body)?;
                    if resp.status().as_u16() == 400 && i < last {
                        continue; // ask again without the switch
                    }
                    if !resp.status().is_success() {
                        return Err(self.error(resp));
                    }
                    let mut hide = HideThinking::default();
                    let mut out = |p: &str| hide.push(p, emit);
                    if self.is_ollama(&c) {
                        for line in lines(resp) {
                            let line = line?;
                            let Ok(event) = serde_json::from_str::<Value>(line.trim()) else { continue };
                            if let Some(p) = event["message"]["content"].as_str().filter(|p| !p.is_empty()) {
                                out(p);
                            }
                            if event["done"] == true {
                                break;
                            }
                        }
                    } else {
                        sse_deltas(lines(resp), &mut out)?;
                    }
                    hide.finish(emit);
                    return Ok(());
                }
                Ok(())
            },
            on_piece,
        )
    }
}

/// The streamed answer without <think>...</think> blocks, also when a tag is split between pieces.
#[derive(Default)]
struct HideThinking {
    buf: String,
    inside: bool,
}

impl HideThinking {
    fn push(&mut self, piece: &str, emit: &mut dyn FnMut(&str)) {
        self.buf.push_str(piece);
        loop {
            let tag = if self.inside { "</think>" } else { "<think>" };
            if let Some(i) = self.buf.find(tag) {
                if !self.inside && i > 0 {
                    emit(&self.buf[..i]);
                }
                let rest = self.buf[i + tag.len()..].to_string();
                self.buf = if self.inside { rest.trim_start().to_string() } else { rest };
                self.inside = !self.inside;
                continue;
            }
            let keep = held(&self.buf, tag);
            let cut = self.buf.len() - keep;
            if !self.inside && cut > 0 {
                emit(&self.buf[..cut]);
            }
            self.buf = self.buf[cut..].to_string();
            break;
        }
    }

    fn finish(&mut self, emit: &mut dyn FnMut(&str)) {
        if !self.buf.is_empty() && !self.inside {
            emit(&self.buf);
        }
        self.buf.clear();
    }
}

/// How many bytes at the end of `text` could be the start of `tag` (held back until the next piece decides).
fn held(text: &str, tag: &str) -> usize {
    (1..tag.len().min(text.len() + 1)).rev().find(|&n| text.is_char_boundary(text.len() - n) && tag.starts_with(&text[text.len() - n..])).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thinking_is_hidden_across_pieces() {
        let mut out = String::new();
        let mut h = HideThinking::default();
        for p in ["Hi <thi", "nk>secret</th", "ink>  there", " friend"] {
            h.push(p, &mut |s| out.push_str(s));
        }
        h.finish(&mut |s| out.push_str(s));
        assert_eq!(out, "Hi there friend");
    }
}
