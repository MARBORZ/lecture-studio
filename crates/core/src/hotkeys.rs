//! Hotkeys: the catalog of actions, their defaults and the rules a user's combination must pass.
//!
//! A combination is a string: modifiers in a fixed order, then the physical key (KeyboardEvent.code, so it works in any
//! layout): "Mod+KeyB", "KeyF", "Ctrl+Mod+Digit5". "Mod" is the platform's command key (⌘ on macOS, Ctrl elsewhere);
//! "Ctrl" on a Mac is the Control key, "Meta" on Windows the Windows key. At most three keys in all. The frontend
//! (lib/hotkeys.ts) binds the actions by id and asks the server while the user records one: the rules live only here.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Global,
    Lesson,
    Player,
}

/// The frontend keeps the same ids in lib/hotkeys.ts.
pub const ACTIONS: [(&str, Scope, &str); 6] = [
    ("sidebar.toggle", Scope::Global, "Mod+KeyB"),
    ("lesson.focus", Scope::Lesson, "KeyF"),
    ("player.toggle", Scope::Player, "Space"),
    ("player.back", Scope::Player, "ArrowLeft"),
    ("player.forward", Scope::Player, "ArrowRight"),
    ("player.mark", Scope::Player, "KeyM"),
];

const MODIFIERS: [&str; 5] = ["Mod", "Ctrl", "Meta", "Alt", "Shift"]; // canonical order
const MAX_KEYS: usize = 3;
static CODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(Key[A-Z]|Digit[0-9]|F([1-9]|1[0-2])|Arrow(Up|Down|Left|Right)|Space|Enter|Escape|Tab|Backspace|Delete|Insert|",
        r"Home|End|PageUp|PageDown|Minus|Equal|Bracket(Left|Right)|Backslash|Semicolon|Quote|Comma|Period|Slash|Backquote|",
        r"Numpad[0-9A-Za-z]+)$"
    ))
    .unwrap()
});

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProblemCode {
    Format,
    TooMany,
    Reserved,
    Conflict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub code: ProblemCode,
    pub action: String,
    pub combo: String,
    /// The action it conflicts with.
    pub other: String,
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let code = serde_json::to_value(self.code).unwrap();
        write!(f, "{}: {} {} {}", code.as_str().unwrap(), self.action, self.combo, self.other)
    }
}

fn action(id: &str) -> Option<(Scope, &'static str)> {
    ACTIONS.iter().find(|a| a.0 == id).map(|a| (a.1, a.2))
}

pub fn default_of(id: &str) -> Option<&'static str> {
    action(id).map(|a| a.1)
}

/// "Mod+Shift+KeyK" -> ({"Mod", "Shift"}, "KeyK"); None if it is not a valid combination string.
pub fn parse(combo: &str) -> Option<(BTreeSet<String>, String)> {
    let parts: Vec<&str> = combo.split('+').collect();
    let (code, mods) = parts.split_last()?;
    let set: BTreeSet<String> = mods.iter().map(|m| m.to_string()).collect();
    if !CODE.is_match(code) || set.len() != mods.len() || mods.iter().any(|m| !MODIFIERS.contains(m)) {
        return None;
    }
    Some((set, code.to_string()))
}

pub fn normalize(combo: &str) -> Option<String> {
    let (mods, code) = parse(combo)?;
    let mut out: Vec<String> = MODIFIERS.iter().filter(|m| mods.contains(**m)).map(|m| m.to_string()).collect();
    out.push(code);
    Some(out.join("+"))
}

/// Mod as the real key on this platform; None when the combination names that key twice (Mod+Meta on a Mac).
fn physical(mods: &BTreeSet<String>, mac: bool) -> Option<BTreeSet<String>> {
    let real = if mac { "Meta" } else { "Ctrl" };
    if mods.contains("Mod") && mods.contains(real) {
        return None;
    }
    Some(mods.iter().map(|m| if m == "Mod" { real.to_string() } else { m.clone() }).collect())
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// Taken by the OS, the browser or text editing: never assignable.
pub fn reserved(combo: &str, mac: bool) -> bool {
    let Some((mods, code)) = parse(combo) else { return false };
    let Some(phys) = physical(&mods, mac) else { return true };
    let code = code.as_str();
    let cmd = if mac { "Meta" } else { "Ctrl" };
    const TEXT_KEYS: [&str; 9] = ["Tab", "Escape", "Enter", "Backspace", "Delete", "Home", "End", "PageUp", "PageDown"];
    const BROWSER_F: [&str; 8] = ["F1", "F3", "F5", "F6", "F7", "F10", "F11", "F12"];
    const CMD_CODES: [&str; 7] = ["Digit0", "Equal", "Minus", "Comma", "Backquote", "Space", "Period"];
    const CMD_SHIFT: [&str; 10] = ["KeyZ", "KeyR", "KeyT", "KeyN", "KeyW", "KeyI", "KeyJ", "KeyC", "KeyA", "Delete"];
    const CMD_LETTERS: &str = "ACVXZYQWRTNLPSFHMODGJUKE";
    if TEXT_KEYS.contains(&code) || BROWSER_F.contains(&code) {
        return true;
    }
    if !mac && (phys.contains("Meta") || (phys == set(&["Alt"]) && (code == "F4" || code == "Space"))) {
        return true; // the Windows key belongs to Windows; Alt+F4 closes, Alt+Space opens the window menu
    }
    if code.starts_with("Arrow") && !phys.is_empty() {
        return true; // with any modifier: selection and word/line moves in text, desktops on a Mac
    }
    if code == "Space" && !phys.is_empty() && phys != set(&["Alt"]) {
        return true; // Shift+Space scrolls up, Ctrl+Space switches the input language, ⌘Space is Spotlight
    }
    if phys == set(&["Ctrl", "Shift"]) && code == "KeyR" {
        return true; // hard reload
    }
    let letter = code.strip_prefix("Key").filter(|l| l.len() == 1 && CMD_LETTERS.contains(*l));
    if phys == set(&[cmd]) && (CMD_CODES.contains(&code) || letter.is_some()) {
        return true;
    }
    if phys == set(&[cmd, "Shift"]) && (CMD_SHIFT.contains(&code) || code == "Equal" || code == "Minus") {
        return true;
    }
    if phys == set(&[cmd, "Alt"]) && ["KeyI", "KeyJ", "KeyC"].contains(&code) {
        return true; // developer tools
    }
    if mac {
        let taken: &[&str] = if phys == set(&["Meta", "Shift"]) {
            &["Digit3", "Digit4", "Digit5", "Digit6"] // screenshots
        } else if phys == set(&["Ctrl", "Meta"]) {
            &["KeyQ", "KeyF", "Space"] // lock screen, full screen, emoji
        } else if phys == set(&["Meta", "Alt"]) {
            &["KeyH", "KeyM", "KeyD", "KeyI", "KeyJ", "KeyC"] // hide others, minimize all, dock, devtools
        } else {
            &[]
        };
        return taken.contains(&code);
    }
    false
}

/// Every action -> its combination ("" = off): the user's override, else the default.
pub fn effective(overrides: &BTreeMap<String, String>) -> Vec<(String, String)> {
    ACTIONS.iter().map(|(id, _, d)| (id.to_string(), overrides.get(*id).cloned().unwrap_or_else(|| d.to_string()))).collect()
}

/// Can `action` take `combo` next to the other current combinations? "" (off) always can.
pub fn check(action_id: &str, combo: &str, overrides: &BTreeMap<String, String>, mac: bool) -> Option<Problem> {
    let problem = |code, combo: &str, other: &str| Some(Problem { code, action: action_id.into(), combo: combo.into(), other: other.into() });
    let Some((_scope, _)) = action(action_id) else { return problem(ProblemCode::Format, combo, "") };
    if combo.is_empty() {
        return None;
    }
    let Some(norm) = normalize(combo) else { return problem(ProblemCode::Format, combo, "") };
    let (mods, _) = parse(&norm).unwrap();
    if physical(&mods, mac).is_none() {
        return problem(ProblemCode::Format, &norm, "");
    }
    if mods.len() + 1 > MAX_KEYS {
        return problem(ProblemCode::TooMany, &norm, "");
    }
    if reserved(&norm, mac) {
        return problem(ProblemCode::Reserved, &norm, "");
    }
    // every scope is active together with every other one (global everywhere, the lesson page has the player)
    for (other, other_combo) in effective(overrides) {
        if other != action_id && !other_combo.is_empty() && normalize(&other_combo).as_deref() == Some(norm.as_str()) {
            return problem(ProblemCode::Conflict, &norm, &other);
        }
    }
    None
}

/// New overrides after a patch ({id: combo | "" | None = default}). The whole result is checked, so swapping two
/// actions in one patch works; the first problem refuses all of it.
pub fn apply(overrides: &BTreeMap<String, String>, change: &BTreeMap<String, Option<String>>, mac: bool) -> Result<BTreeMap<String, String>, Problem> {
    let mut result = overrides.clone();
    for (id, combo) in change {
        let Some((_, default)) = action(id) else {
            return Err(Problem { code: ProblemCode::Format, action: id.clone(), combo: combo.clone().unwrap_or_default(), other: String::new() });
        };
        match combo {
            None => {
                result.remove(id);
            }
            Some(c) if normalize(c).as_deref() == Some(default) => {
                result.remove(id);
            }
            Some(c) => {
                result.insert(id.clone(), normalize(c).unwrap_or_else(|| c.clone()));
            }
        }
    }
    let now: BTreeMap<String, String> = effective(&result).into_iter().collect();
    for id in change.keys() {
        if let Some(p) = check(id, &now[id], &result, mac) {
            return Err(p);
        }
    }
    Ok(result)
}

pub const IS_MAC: bool = cfg!(target_os = "macos");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules() {
        assert_eq!(normalize("Shift+Mod+KeyK").as_deref(), Some("Mod+Shift+KeyK"));
        assert!(normalize("Mod+Mod+KeyK").is_none());
        assert!(reserved("Mod+KeyC", true));
        assert!(reserved("Meta+Shift+Digit4", true));
        assert!(reserved("Meta+Shift+Digit4", false)); // the Windows key is Windows'
        assert!(!reserved("Alt+KeyK", true));
        let none = BTreeMap::new();
        assert_eq!(check("player.mark", "KeyF", &none, true).unwrap().code, ProblemCode::Conflict);
        assert_eq!(check("player.mark", "Ctrl+Alt+Shift+KeyK", &none, true).unwrap().code, ProblemCode::TooMany);
        assert!(check("player.mark", "", &none, true).is_none());
    }

    #[test]
    fn swapping_two_actions_in_one_patch_works() {
        let change = BTreeMap::from([("lesson.focus".to_string(), Some("KeyM".to_string())), ("player.mark".to_string(), Some("KeyF".to_string()))]);
        let out = apply(&BTreeMap::new(), &change, true).unwrap();
        assert_eq!(out["lesson.focus"], "KeyM");
        let back = apply(&out, &BTreeMap::from([("lesson.focus".to_string(), None)]), true);
        assert!(back.is_err()); // F is player.mark's now
    }
}
