//! What a model writes, made fit to keep: no emoji, no fence around the whole reply, timecodes in our format and
//! within the recording. Used for audits, assistant answers and MCP writes.

use std::sync::LazyLock;

use regex::Regex;

use crate::timeline::normalize_timecodes;

static EMOJI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("[\u{1F000}-\u{1FAFF}\u{2600}-\u{27BF}\u{1F1E6}-\u{1F1FF}\u{2B00}-\u{2BFF}\u{FE0F}\u{200D}]").unwrap());
static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ \t]{2,}").unwrap());
static FENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)^```(?:markdown|md)?\s*\n(.*)\n```\s*$").unwrap());

pub fn strip_emoji(text: &str) -> String {
    SPACES.replace_all(&EMOJI.replace_all(text, ""), " ").into_owned()
}

pub fn clean_output(text: &str, duration: Option<f64>, timed: bool) -> String {
    let text = strip_emoji(text);
    let text = text.trim();
    let text = FENCE.replace(text, "$1").into_owned();
    if timed { normalize_timecodes(&text, duration) } else { text }
}

#[cfg(test)]
mod tests {
    #[test]
    fn unwraps_and_strips() {
        assert_eq!(super::clean_output("```markdown\n# Тема 🚀\n- [1:05] x\n```", Some(100.0), false), "# Тема \n- [1:05] x");
    }
}
