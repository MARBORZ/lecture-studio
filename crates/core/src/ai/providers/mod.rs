//! Transport only: each provider turns a chat into an answer.

pub mod anthropic;
pub mod claude_code;
pub mod gemini;
pub mod local;
pub mod openai_compat;

/// Text pieces of an OpenAI-style stream (`data: {...}` lines, `data: [DONE]` at the end).
pub(crate) fn sse_deltas(lines: impl Iterator<Item = super::Result<String>>, on_piece: &mut dyn FnMut(&str)) -> super::Result<()> {
    for line in lines {
        let line = line?;
        let Some(data) = line.strip_prefix("data:") else { continue };
        let data = data.trim();
        if data == "[DONE]" {
            return Ok(());
        }
        let Ok(event) = serde_json::from_str::<serde_json::Value>(data) else { continue };
        if let Some(piece) = event.pointer("/choices/0/delta/content").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            on_piece(piece);
        }
    }
    Ok(())
}
