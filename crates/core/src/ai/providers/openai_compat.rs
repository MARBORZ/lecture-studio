//! Chat Completions, shared by the providers that speak OpenAI's protocol: ChatGPT and DeepSeek. Reasoning models
//! (gpt-5*, o*, deepseek-reasoner) take no temperature.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use regex::Regex;
use serde_json::{Value, json};

use super::sse_deltas;
use crate::ai::retry::{stream_with_retry, with_retry};
use crate::ai::{Chat, Image, Info, Msg, Result, check, http, lines};
use crate::settings::Provider;

const OPENAI_API: &str = "https://api.openai.com/v1";

pub static OPENAI: Info = Info {
    category: "openai",
    default_model: "gpt-5-mini",
    supported_models: &["gpt-5-mini", "gpt-5", "gpt-5-nano", "gpt-4.1", "gpt-4.1-mini", "gpt-4o"],
    can_transcribe_audio: false,
    can_see_images: true,
    can_watch_video: false,
    max_context_tokens: 400_000,
    default_context_tokens: 128_000,
};

pub static DEEPSEEK: Info = Info {
    category: "deepseek",
    default_model: "deepseek-chat",
    supported_models: &["deepseek-chat", "deepseek-reasoner", "deepseek-v4-flash", "deepseek-v4-pro"],
    can_transcribe_audio: false,
    can_see_images: false,
    can_watch_video: false,
    max_context_tokens: 128_000,
    default_context_tokens: 64_000,
};

static REASONING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(gpt-5|o\d)").unwrap());

pub struct Compat {
    provider: Provider,
    url: &'static str,
    label: &'static str,
    key: String,
    model: String,
}

impl Compat {
    pub fn openai(key: String, model: String) -> Self {
        Self { provider: Provider::Openai, url: "https://api.openai.com/v1/chat/completions", label: "ChatGPT", key, model }
    }
    pub fn deepseek(key: String, model: String) -> Self {
        Self { provider: Provider::Deepseek, url: "https://api.deepseek.com/chat/completions", label: "DeepSeek", key, model }
    }

    fn payload(&self, messages: &[Msg], system: &str, temperature: f64, images: &[Image]) -> Value {
        let mut msgs: Vec<Value> = Vec::new();
        if !system.is_empty() {
            msgs.push(json!({ "role": "system", "content": system }));
        }
        msgs.extend(messages.iter().map(|m| json!({ "role": m.role, "content": m.content })));
        let vision = self.provider == Provider::Openai && !images.is_empty() && messages.last().is_some_and(|m| m.role == "user");
        if vision {
            let mut parts = vec![json!({ "type": "text", "text": messages.last().unwrap().content })];
            parts.extend(images.iter().map(|i| {
                json!({ "type": "image_url", "image_url": { "url": format!("data:{};base64,{}", i.mime, base64::engine::general_purpose::STANDARD.encode(&i.data)) } })
            }));
            *msgs.last_mut().unwrap() = json!({ "role": "user", "content": parts });
        }
        match self.provider {
            Provider::Openai => {
                let mut p = json!({ "model": self.model, "messages": msgs, "max_completion_tokens": 16_000 });
                if !REASONING.is_match(&self.model) {
                    p["temperature"] = json!(temperature);
                } else if self.model.starts_with("gpt-5") {
                    p["reasoning_effort"] = json!("low"); // the default "medium" spends most of the time thinking
                }
                p
            }
            _ => {
                let mut p = json!({ "model": self.model, "messages": msgs, "max_tokens": 8000 });
                if self.model != "deepseek-reasoner" {
                    p["temperature"] = json!(temperature);
                }
                // DeepSeek V4 thinks before every answer by default: off, an audit is 2–3× faster and complete
                // (measured: 78 s → 32 s on a 54k-character lecture, and the thinking run dropped half the lecture)
                if self.model != "deepseek-reasoner" {
                    p["thinking"] = json!({ "type": "disabled" });
                }
                p
            }
        }
    }

    fn post(&self, payload: &Value) -> Result<reqwest::blocking::Response> {
        check(http(600).post(self.url).bearer_auth(&self.key).json(payload).send()?, self.label)
    }
}

impl Chat for Compat {
    fn provider(&self) -> Provider {
        self.provider
    }
    fn model(&self) -> &str {
        &self.model
    }

    fn chat(&self, messages: &[Msg], system: &str, temperature: f64, images: &[Image]) -> Result<String> {
        let payload = self.payload(messages, system, temperature, images);
        with_retry(self.label, &|| false, || {
            let body: Value = self.post(&payload)?.json()?;
            Ok(body.pointer("/choices/0/message/content").and_then(|v| v.as_str()).unwrap_or("").to_string())
        })
    }

    fn stream_chat(&self, messages: &[Msg], system: &str, temperature: f64, images: &[Image], on_piece: &mut dyn FnMut(&str)) -> Result<()> {
        let mut payload = self.payload(messages, system, temperature, images);
        payload["stream"] = json!(true);
        stream_with_retry(self.label, |emit| sse_deltas(lines(self.post(&payload)?), emit), on_piece)
    }
}

static MODELS: LazyLock<Mutex<HashMap<String, (Instant, Vec<String>)>>> = LazyLock::new(Default::default);
static CHAT_MODEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(gpt-|o\d|chatgpt-)").unwrap());
static NOT_CHAT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(audio|realtime|transcribe|tts|image|search|embedding|moderation|instruct)").unwrap());

/// The account's chat models from /v1/models, newest first by name (an hour per key); the defaults when unreadable.
pub fn list_models(key: &str) -> Vec<String> {
    if let Some((at, models)) = MODELS.lock().unwrap().get(key)
        && at.elapsed() < Duration::from_secs(3600) {
            return models.clone();
        }
    let defaults = || OPENAI.supported_models.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let fetched = (|| -> Option<Vec<String>> {
        let resp = http(15).get(format!("{OPENAI_API}/models")).bearer_auth(key).send().ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let body: Value = resp.json().ok()?;
        let mut ids: Vec<String> = body["data"].as_array()?.iter().filter_map(|m| m["id"].as_str()).filter(|i| CHAT_MODEL.is_match(i) && !NOT_CHAT.is_match(i)).map(String::from).collect();
        ids.sort_by(|a, b| b.cmp(a));
        (!ids.is_empty()).then_some(ids)
    })();
    match fetched {
        Some(models) => {
            MODELS.lock().unwrap().insert(key.to_string(), (Instant::now(), models.clone()));
            models
        }
        None => defaults(),
    }
}
