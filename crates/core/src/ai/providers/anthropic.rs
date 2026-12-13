//! Claude by API key: the Messages API. The system prompt is its own field; images go as base64 blocks in the last
//! user message. 529 (overloaded) is retried like 503.

use base64::Engine;
use serde_json::{Value, json};

use crate::ai::retry::{stream_with_retry, with_retry};
use crate::ai::{AiError, Chat, Image, Info, Msg, Result, check, http, lines};
use crate::settings::Provider;

const API_URL: &str = "https://api.anthropic.com/v1/messages";
const API_VERSION: &str = "2023-06-01";

pub static INFO: Info = Info {
    category: "anthropic",
    default_model: "claude-sonnet-5-5",
    supported_models: &["claude-sonnet-5-5", "claude-opus-5-5", "claude-haiku-5-5"],
    can_transcribe_audio: false,
    can_see_images: true,
    can_watch_video: false,
    max_context_tokens: 1_000_000,
    default_context_tokens: 200_000,
};

pub struct Anthropic {
    pub key: String,
    pub model: String,
}

impl Anthropic {
    fn payload(&self, messages: &[Msg], system: &str, temperature: f64, images: &[Image]) -> Value {
        let mut msgs: Vec<Value> = messages.iter().map(|m| json!({ "role": m.role, "content": m.content })).collect();
        if let (false, Some(last)) = (images.is_empty(), messages.last().filter(|m| m.role == "user")) {
            let mut blocks: Vec<Value> = images
                .iter()
                .map(|i| json!({ "type": "image", "source": { "type": "base64", "media_type": i.mime, "data": base64::engine::general_purpose::STANDARD.encode(&i.data) } }))
                .collect();
            blocks.push(json!({ "type": "text", "text": last.content }));
            *msgs.last_mut().unwrap() = json!({ "role": "user", "content": blocks });
        }
        let mut p = json!({ "model": self.model, "max_tokens": 16_000, "messages": msgs, "temperature": temperature });
        if !system.is_empty() {
            p["system"] = json!(system);
        }
        p
    }

    fn post(&self, payload: &Value) -> Result<reqwest::blocking::Response> {
        let resp = http(600)
            .post(API_URL)
            .header("x-api-key", &self.key)
            .header("anthropic-version", API_VERSION)
            .json(payload)
            .send()?;
        check(resp, "Claude")
    }
}

impl Chat for Anthropic {
    fn provider(&self) -> Provider {
        Provider::Anthropic
    }
    fn model(&self) -> &str {
        &self.model
    }

    fn chat(&self, messages: &[Msg], system: &str, temperature: f64, images: &[Image]) -> Result<String> {
        let payload = self.payload(messages, system, temperature, images);
        with_retry("Claude", &|| false, || {
            let body: Value = self.post(&payload)?.json()?;
            Ok(body["content"].as_array().into_iter().flatten().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect())
        })
    }

    fn stream_chat(&self, messages: &[Msg], system: &str, temperature: f64, images: &[Image], on_piece: &mut dyn FnMut(&str)) -> Result<()> {
        let mut payload = self.payload(messages, system, temperature, images);
        payload["stream"] = json!(true);
        stream_with_retry(
            "Claude",
            |emit| {
                for line in lines(self.post(&payload)?) {
                    let line = line?;
                    let Some(data) = line.strip_prefix("data:") else { continue };
                    let Ok(event) = serde_json::from_str::<Value>(data.trim()) else { continue };
                    if event["type"] == "error" {
                        let text = event.to_string();
                        let status = if text.contains("overloaded") { 529 } else { 500 };
                        return Err(AiError::Http { status, message: format!("Claude: {}", text.chars().take(300).collect::<String>()) });
                    }
                    if event["type"] == "content_block_delta" && event["delta"]["type"] == "text_delta"
                        && let Some(t) = event["delta"]["text"].as_str().filter(|t| !t.is_empty()) {
                            emit(t);
                        }
                }
                Ok(())
            },
            on_piece,
        )
    }
}
