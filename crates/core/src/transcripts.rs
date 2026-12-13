//! segments.json is the canonical transcript; every other transcript file is derived here. Plus the language of a
//! transcript and which language an audit is written in.

use std::path::Path;

use crate::fs::{read_json, write_json, write_text};
use crate::models::Segment;
use crate::storage::artifacts as a;
use crate::timeline::{TimeMap, format_srt, format_tc};
use crate::whisper::Phrase;

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// Engine output on the clean timeline -> segments with the original times attached.
pub fn from_clean(raw: &[Phrase], map: &TimeMap) -> Vec<Segment> {
    raw.iter()
        .filter(|r| !r.text.trim().is_empty())
        .map(|r| {
            let cs = round3(r.clean_start);
            let mut ce = round3(r.clean_end);
            if ce <= cs {
                ce = cs + 1.0;
            }
            Segment { clean_start: cs, clean_end: ce, orig_start: map.clean_to_orig(cs), orig_end: map.clean_to_orig(ce), text: r.text.trim().to_string() }
        })
        .collect()
}

/// segments.json + plain txt, [MM:SS] txt on both timelines, SRT on both timelines.
pub fn write_all(lesson_dir: &Path, segments: &[Segment]) -> std::io::Result<()> {
    let mut plain = Vec::new();
    let mut clean_ts = Vec::new();
    let mut orig_ts = Vec::new();
    let mut clean_srt = Vec::new();
    let mut orig_srt = Vec::new();
    for (i, s) in segments.iter().enumerate() {
        let n = i + 1;
        plain.push(s.text.clone());
        clean_ts.push(format!("[{}] {}", format_tc(s.clean_start), s.text));
        orig_ts.push(format!("[{}] {}", format_tc(s.orig_start), s.text));
        clean_srt.push(format!("{n}\n{} --> {}\n{}\n", format_srt(s.clean_start), format_srt(s.clean_end), s.text));
        orig_srt.push(format!("{n}\n{} --> {}\n{}\n", format_srt(s.orig_start), format_srt(s.orig_end), s.text));
    }
    write_json(&lesson_dir.join(a::SEGMENTS), segments)?;
    write_text(&lesson_dir.join(a::PLAIN), &(plain.join("\n\n") + "\n"))?;
    write_text(&lesson_dir.join(a::CLEAN_TS), &(clean_ts.join("\n") + "\n"))?;
    write_text(&lesson_dir.join(a::ORIG_TS), &(orig_ts.join("\n") + "\n"))?;
    write_text(&lesson_dir.join(a::CLEAN_SRT), &clean_srt.join("\n"))?;
    write_text(&lesson_dir.join(a::ORIG_SRT), &orig_srt.join("\n"))?;
    Ok(())
}

pub fn load(lesson_dir: &Path) -> Vec<Segment> {
    read_json(&lesson_dir.join(a::SEGMENTS)).unwrap_or_default()
}

/// AI input: one "[MM:SS] text" line per phrase on the clean timeline.
pub fn compact(segments: &[Segment]) -> String {
    segments.iter().map(|s| format!("[{}] {}", format_tc(s.clean_start), s.text)).collect::<Vec<_>>().join("\n")
}

/// The language of a transcript by its script: Cyrillic -> "ru", Latin -> "en"; "" with too little text to tell.
pub fn detect_language(text: &str) -> String {
    let letters: Vec<char> = text.chars().filter(|c| c.is_alphabetic()).collect();
    if letters.len() < 20 {
        return String::new();
    }
    let cyrillic = letters.iter().filter(|c| ('\u{0400}'..='\u{04ff}').contains(*c)).count();
    if cyrillic as f64 / letters.len() as f64 > 0.3 { "ru".into() } else { "en".into() }
}

/// The audit's language for a choice: interface (default), recording (spoken in the lecture), or an explicit code.
pub fn resolve_language(choice: &str, ui: &str, speech: &str) -> String {
    match choice {
        "interface" => ui.into(),
        "recording" => if speech.is_empty() { ui.into() } else { speech.into() },
        other => other.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language() {
        assert_eq!(detect_language("это лекция про функции и аргументы в питоне"), "ru");
        assert_eq!(detect_language("this lecture is about functions and arguments"), "en");
        assert_eq!(detect_language("ok"), "");
        assert_eq!(resolve_language("recording", "ru", ""), "ru");
        assert_eq!(resolve_language("recording", "ru", "en"), "en");
    }

    #[test]
    fn files_are_derived() {
        let dir = std::env::temp_dir().join(format!("ls-tr-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let map = TimeMap::new(TimeMap::build(&[(10.0, 20.0)], None));
        let segs = from_clean(&[Phrase { clean_start: 1.0, clean_end: 1.0, text: " привет ".into() }], &map);
        assert_eq!((segs[0].clean_end, segs[0].orig_start, segs[0].text.as_str()), (2.0, 11.0, "привет"));
        write_all(&dir, &segs).unwrap();
        assert_eq!(crate::fs::read_text(&dir.join(a::CLEAN_SRT)), "1\n00:00:01,000 --> 00:00:02,000\nпривет\n");
        assert_eq!(load(&dir).len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
