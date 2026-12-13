//! The single time module. Two timelines exist for every lesson:
//!   clean — the silence-cut timeline; clean_speech.mp3 and clean_video.mp4 play on it, and every timecode shown or
//!           written into an audit uses it;
//!   orig  — the original recording's timeline, informational only.
//! TimeMap converts between them. Span boundaries are snapped to the video frame grid before cutting, so the audio and
//! video clean timelines are identical.

use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};

/// [MM:SS] or [H:MM:SS] / [HH:MM:SS], optionally wrapped in a `code span` (unwrapped on rewrite).
pub static TIMECODE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(`?)\[(\d{1,2}):(\d{2})(?::(\d{2}))?\](`?)").unwrap());
static SRT_TIME_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d{1,2}):(\d{2}):(\d{2})[,.](\d{1,3})").unwrap());

pub type Span = (f64, f64);

/// 12.7 -> "00:12", 3725 -> "01:02:05".
pub fn format_tc(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 { format!("{h:02}:{m:02}:{s:02}") } else { format!("{m:02}:{s:02}") }
}

/// 12.345 -> "00:00:12,345".
pub fn format_srt(seconds: f64) -> String {
    let ms_total = (seconds.max(0.0) * 1000.0).round() as u64;
    let (h, rem) = (ms_total / 3_600_000, ms_total % 3_600_000);
    let (m, rem) = (rem / 60_000, rem % 60_000);
    let (s, ms) = (rem / 1000, rem % 1000);
    format!("{h:02}:{m:02}:{s:02},{ms:03}")
}

/// "MM:SS", "HH:MM:SS", "SS(.sss)", "00:00:01,500" -> seconds.
pub fn parse_tc(value: &str) -> f64 {
    let value = value.trim().trim_matches(|c| c == '[' || c == ']').replace(',', ".");
    let parts: Option<Vec<f64>> = value.split(':').map(|p| p.parse::<f64>().ok()).collect();
    match parts {
        Some(nums) => nums.into_iter().fold(0.0, |acc, n| acc * 60.0 + n),
        None => Regex::new(r"\d+(?:\.\d+)?").unwrap().find(&value).and_then(|m| m.as_str().parse().ok()).unwrap_or(0.0),
    }
}

fn match_seconds(c: &Captures) -> f64 {
    let a: f64 = c[2].parse().unwrap_or(0.0);
    let b: f64 = c[3].parse().unwrap_or(0.0);
    match c.get(4) {
        Some(sec) => a * 3600.0 + b * 60.0 + sec.as_str().parse::<f64>().unwrap_or(0.0),
        None => a * 60.0 + b,
    }
}

fn round_to(x: f64, places: i32) -> f64 {
    let f = 10f64.powi(places);
    (x * f).round() / f
}

/// Round span boundaries to the nearest video frame so audio and video cut identically.
pub fn frame_snap(spans: &[Span], fps: Option<f64>, duration: Option<f64>) -> Vec<Span> {
    let Some(fps) = fps.filter(|f| *f > 0.0) else {
        return spans.iter().map(|&(s, e)| (round_to(s, 3), round_to(e, 3))).collect();
    };
    let frame = 1.0 / fps;
    let mut out: Vec<Span> = Vec::new();
    for &(s, e) in spans {
        let mut s2 = round_to((s / frame).round() * frame, 6);
        let mut e2 = round_to((e / frame).round() * frame, 6);
        if let Some(d) = duration {
            e2 = e2.min(d);
        }
        if let Some(last) = out.last() {
            if s2 < last.1 {
                s2 = last.1;
            }
        }
        if e2 - s2 >= frame {
            out.push((s2, e2));
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MapEntry {
    #[serde(default)]
    pub segment_index: usize,
    pub orig_start: f64,
    pub orig_end: f64,
    pub clean_start: f64,
    pub clean_end: f64,
}

/// clean <-> orig conversion over the list of kept speech spans (time_map.json).
#[derive(Debug, Clone, Default)]
pub struct TimeMap {
    pub entries: Vec<MapEntry>,
}

impl TimeMap {
    pub fn new(entries: Vec<MapEntry>) -> Self {
        Self { entries }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clean_duration(&self) -> f64 {
        self.entries.last().map_or(0.0, |e| e.clean_end)
    }

    pub fn orig_duration(&self) -> f64 {
        self.entries.last().map_or(0.0, |e| e.orig_end)
    }

    /// Index of the last entry whose `key` start is <= t (bisect_right - 1).
    fn floor(&self, t: f64, key: fn(&MapEntry) -> f64) -> Option<usize> {
        let n = self.entries.partition_point(|e| key(e) <= t);
        n.checked_sub(1)
    }

    pub fn clean_to_orig(&self, t: f64) -> f64 {
        if self.entries.is_empty() {
            return t;
        }
        let e = self.entries[self.floor(t, |e| e.clean_start).unwrap_or(0)];
        round_to((e.orig_start + (t - e.clean_start).max(0.0)).min(e.orig_end), 3)
    }

    /// A point inside a cut pause maps to the cut point (the start of the next kept span).
    pub fn orig_to_clean(&self, t: f64) -> f64 {
        if self.entries.is_empty() {
            return t;
        }
        let Some(i) = self.floor(t, |e| e.orig_start) else { return 0.0 };
        let e = self.entries[i];
        if t <= e.orig_end { round_to(e.clean_start + (t - e.orig_start), 3) } else { round_to(e.clean_end, 3) }
    }

    /// time_map.json payload for kept spans laid end to end.
    pub fn build(spans: &[Span], clean_lengths: Option<&[f64]>) -> Vec<MapEntry> {
        let mut cursor = 0.0;
        spans
            .iter()
            .enumerate()
            .map(|(idx, &(s, e))| {
                let length = clean_lengths.map_or(e - s, |l| l[idx]);
                let entry = MapEntry {
                    segment_index: idx,
                    orig_start: round_to(s, 3),
                    orig_end: round_to(e, 3),
                    clean_start: round_to(cursor, 3),
                    clean_end: round_to(cursor + length, 3),
                };
                cursor += length;
                entry
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SrtItem {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

pub fn parse_srt(text: &str) -> Vec<SrtItem> {
    let blocks = Regex::new(r"\n\s*\n").unwrap();
    let mut items = Vec::new();
    for block in blocks.split(text.trim()) {
        let lines: Vec<&str> = block.trim().lines().filter(|l| !l.trim().is_empty()).collect();
        let Some(arrow) = lines.iter().position(|l| l.contains("-->")) else { continue };
        let times: Vec<f64> = SRT_TIME_RE
            .captures_iter(lines[arrow])
            .map(|c| {
                let ms = format!("{:0<3}", &c[4]);
                c[1].parse::<f64>().unwrap() * 3600.0 + c[2].parse::<f64>().unwrap() * 60.0 + c[3].parse::<f64>().unwrap() + ms.parse::<f64>().unwrap() / 1000.0
            })
            .collect();
        if times.len() < 2 {
            continue;
        }
        let body = lines[arrow + 1..].join(" ").trim().to_string();
        if !body.is_empty() {
            items.push(SrtItem { start: times[0], end: times[1], text: body });
        }
    }
    items
}

/// Apply transform to every [MM:SS] / [HH:MM:SS]; None removes the timecode (and one space before it).
pub fn rewrite_timecodes(text: &str, transform: impl Fn(f64) -> Option<f64>) -> String {
    const GONE: &str = "\u{0}";
    let replaced = TIMECODE_RE.replace_all(text, |c: &Captures| {
        // a backtick on one side only is not a code span: keep it
        let (open, close) = (&c[1], &c[5]);
        let (lead, trail) = if open == close { ("", "") } else { (open, close) };
        match transform(match_seconds(c)) {
            None => format!("{lead}{GONE}{trail}"),
            Some(t) => format!("{lead}[{}]{trail}", format_tc(t)),
        }
    });
    Regex::new(r"[ \t]?\x00").unwrap().replace_all(&replaced, "").into_owned()
}

/// Canonical format; drop timecodes beyond the clean duration (model hallucinations).
pub fn normalize_timecodes(text: &str, duration: Option<f64>) -> String {
    let limit = duration.filter(|d| *d > 0.0).map(|d| d + 1.0);
    rewrite_timecodes(text, |t| if limit.is_some_and(|l| t > l) { None } else { Some(t) })
}

pub fn timecodes_in(text: &str) -> Vec<f64> {
    TIMECODE_RE.captures_iter(text).map(|c| match_seconds(&c)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(format_tc(12.7), "00:12");
        assert_eq!(format_tc(3725.0), "01:02:05");
        assert_eq!(format_srt(12.345), "00:00:12,345");
        assert_eq!(parse_tc("[01:05]"), 65.0);
        assert_eq!(parse_tc("00:00:01,500"), 1.5);
        assert_eq!(parse_tc("около 7.5 c"), 7.5);
    }

    #[test]
    fn roundtrip_clean_orig() {
        let map = TimeMap::new(TimeMap::build(&[(10.0, 20.0), (30.0, 45.0)], None));
        assert_eq!(map.clean_to_orig(5.0), 15.0);
        assert_eq!(map.clean_to_orig(12.0), 32.0);
        assert_eq!(map.orig_to_clean(32.0), 12.0);
        assert_eq!(map.orig_to_clean(25.0), 10.0); // inside a cut pause: the cut point
        assert_eq!(map.orig_to_clean(5.0), 0.0);
        assert_eq!(map.clean_duration(), 25.0);
    }

    #[test]
    fn timecodes_normalized_and_dropped() {
        assert_eq!(normalize_timecodes("a `[1:05]` b [99:00] c", Some(600.0)), "a [01:05] b c");
        assert_eq!(timecodes_in("[00:10] x [1:00:00]"), vec![10.0, 3600.0]);
    }

    #[test]
    fn srt_and_snap() {
        let items = parse_srt("1\n00:00:01,000 --> 00:00:03,5\nпервая\n\n2\n00:00:04,000 --> 00:00:06,000\nвторая\n");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].end, 3.5);
        assert_eq!(frame_snap(&[(0.01, 1.02), (1.0, 1.01)], Some(25.0), None), vec![(0.0, 1.04)]);
    }
}
