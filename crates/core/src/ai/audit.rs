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
    // every request on a thread of its own (a fresh client of the same provider and model): a cancel returns at once
    let (p, model) = (provider.provider(), provider.model().to_string());
    let fresh = move || super::get(p, Some(&model)).map_err(AiError::Other);
    let n = chunks.len();
    let started = std::time::Instant::now();
    if n == 1 {
        progress(0.1, &tr!("audit.start"));
        let (prompt, system) = (prompts::audit_prompt(transcript, timed), systems[0].clone());
        let raw = super::cancellable(cancelled, move || fresh()?.generate_text(&prompt, &system))?;
        tracing::info!("audit: one request, {} chars in {:.1}s", transcript.chars().count(), started.elapsed().as_secs_f64());
        return Ok(clean_output(&raw, duration, timed));
    }
    // the parts' notes at once (a cloud API takes several requests; a local model one at a time)
    progress(0.05, &tr!("audit.part", i = 1, n = n));
    let workers = super::workers_for(p);
    let (chunks_owned, notes_system, fresh_part) = (chunks.clone(), systems[1].clone(), fresh.clone());
    let notes = super::parallel(
        n,
        workers,
        cancelled,
        &mut |done| progress(done as f64 / (n + 1) as f64, &tr!("audit.part", i = (done + 1).min(n), n = n)),
        move |i, _| fresh_part()?.generate_text(&prompts::chunk_notes_prompt(&chunks_owned[i], i + 1, n), &notes_system),
    )?;
    tracing::info!("audit: {n} parts ({workers} at once) in {:.1}s", started.elapsed().as_secs_f64());
    progress(n as f64 / (n + 1) as f64, &tr!("audit.merge"));
    let joined = fit_notes(provider, notes, limit, &systems[2])?;
    let merge_system = systems[2].clone();
    let raw = super::cancellable(cancelled, move || fresh()?.generate_text(&joined, &merge_system))?;
    tracing::info!("audit: merged, {:.1}s in all", started.elapsed().as_secs_f64());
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
