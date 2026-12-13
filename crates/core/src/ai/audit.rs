//! The audit algorithm, once for every provider: a short transcript goes in one request; a long one is cut on line
//! boundaries into parts that fit the provider's window, each part becomes notes, and the notes are merged (in rounds
//! when even they do not fit a small local window).

use super::output::clean_output;
use super::{AiError, CHARS_PER_TOKEN, Chat, Result, prompts};
use crate::tr;

pub const CHUNK_CHARS: usize = 30_000;
const SEPARATOR: &str = "\n\n---\n\n";

/// Split on line boundaries into chunks of at most ~limit chars.
pub fn split_lines(text: &str, limit: usize) -> Vec<String> {
    let (mut chunks, mut buf, mut size) = (Vec::new(), Vec::<&str>::new(), 0usize);
    for line in text.lines() {
        let len = line.chars().count();
        if !buf.is_empty() && size + len > limit {
            chunks.push(buf.join("\n"));
            buf.clear();
            size = 0;
        }
        buf.push(line);
        size += len + 1;
    }
    if !buf.is_empty() {
        chunks.push(buf.join("\n"));
    }
    chunks
}

/// Characters of material one request may carry next to `system`, leaving room for the answer.
pub fn part_limit(provider: &dyn Chat, system: &str) -> usize {
    let Some(window) = provider.audit_window_tokens() else { return CHUNK_CHARS };
    let answer = (window / 4).clamp(1024, 4096);
    let room = ((window - answer) as f64 * CHARS_PER_TOKEN as f64 * 0.9) as i64 - system.chars().count() as i64 - 500;
    room.clamp(2000, CHUNK_CHARS as i64) as usize
}

/// Audit markdown from a compact "[MM:SS] text" transcript (clean timeline), written in `language`.
pub fn write(
    provider: &dyn Chat,
    transcript: &str,
    duration: Option<f64>,
    timed: bool,
    progress: &dyn Fn(f64, &str),
    cancelled: &dyn Fn() -> bool,
    language: &str,
) -> Result<String> {
    if transcript.trim().is_empty() {
        return Err(AiError::Other(tr!("audit.empty")));
    }
    let systems = [prompts::audit_system(timed, language), prompts::chunk_notes_system(timed, language), prompts::merge_system(timed, language)];
    let longest = systems.iter().max_by_key(|s| s.len()).unwrap();
    let limit = part_limit(provider, longest);
    let chunks = split_lines(transcript, limit);
    if chunks.len() == 1 {
        progress(0.1, &tr!("audit.start"));
        let raw = provider.generate_text(&prompts::audit_prompt(transcript, timed), &systems[0])?;
        return Ok(clean_output(&raw, duration, timed));
    }
    let n = chunks.len();
    let mut notes = Vec::with_capacity(n);
    for (i, chunk) in chunks.iter().enumerate() {
        if cancelled() {
            return Err(AiError::Cancelled);
        }
        progress(i as f64 / (n + 1) as f64, &tr!("audit.part", i = i + 1, n = n));
        notes.push(provider.generate_text(&prompts::chunk_notes_prompt(chunk, i + 1, n), &systems[1])?);
    }
    progress(n as f64 / (n + 1) as f64, &tr!("audit.merge"));
    let joined = fit_notes(provider, notes, limit, &systems[2])?;
    let raw = provider.generate_text(&joined, &systems[2])?;
    Ok(clean_output(&raw, duration, timed))
}

/// The parts' notes joined for the final merge. When they do not fit the window, groups of them are merged first,
/// round after round, until they do.
pub fn fit_notes(provider: &dyn Chat, mut notes: Vec<String>, limit: usize, merge_system: &str) -> Result<String> {
    let len = |v: &[String]| v.join(SEPARATOR).chars().count();
    while len(&notes) > limit && notes.len() > 1 {
        let mut groups: Vec<Vec<String>> = vec![vec![]];
        for note in &notes {
            let last = groups.last_mut().unwrap();
            let mut probe = last.clone();
            probe.push(note.clone());
            if !last.is_empty() && len(&probe) > limit {
                groups.push(vec![]);
            }
            groups.last_mut().unwrap().push(note.clone());
        }
        if groups.iter().all(|g| g.len() == 1) {
            // every note alone is near the limit: pairs, each cut to fit
            let half = (limit / 2).saturating_sub(SEPARATOR.len());
            groups = notes.chunks(2).map(|pair| pair.iter().map(|n| n.chars().take(half).collect()).collect()).collect();
        }
        notes = groups
            .into_iter()
            .map(|g| if g.len() > 1 { provider.generate_text(&g.join(SEPARATOR), merge_system) } else { Ok(g.into_iter().next().unwrap()) })
            .collect::<Result<_>>()?;
    }
    Ok(notes.join(SEPARATOR).chars().take(limit).collect())
}

#[cfg(test)]
mod tests {
    #[test]
    fn splits_on_lines() {
        let text = (0..10).map(|i| format!("[00:0{i}] {}", "x".repeat(20))).collect::<Vec<_>>().join("\n");
        let parts = super::split_lines(&text, 60);
        assert!(parts.len() > 3);
        assert_eq!(parts.join("\n"), text);
    }
}
