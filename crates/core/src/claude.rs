//! The user's own Claude Code, found on this computer and signed in by `claude` itself (rule 9: the app reads nothing
//! of the sign-in, it only asks `claude auth status`). The Claude Code provider lives with the AI providers.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const STATUS_TTL: Duration = Duration::from_secs(30);

/// The `claude` executable: LECTURE_STUDIO_CLAUDE_BIN (tests), PATH, or the usual install places (an app started from
/// the Dock or Finder has a short PATH).
pub fn claude_bin() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("LECTURE_STUDIO_CLAUDE_BIN") {
        return Some(PathBuf::from(p));
    }
    let names: &[&str] = if cfg!(windows) { &["claude.exe", "claude.cmd", "claude"] } else { &["claude"] };
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    let home = dirs::home_dir().unwrap_or_default();
    dirs.extend([home.join(".local/bin"), home.join(".claude/local"), PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin")]);
    dirs.iter().flat_map(|d| names.iter().map(move |n| d.join(n))).find(|p| p.is_file())
}

static STATUS: Mutex<Option<(Instant, bool)>> = Mutex::new(None);

/// `claude` is installed and says it is signed in. Cached for 30 seconds; never fails.
pub fn signed_in() -> bool {
    let mut cache = STATUS.lock().unwrap();
    if let Some((at, ok)) = *cache {
        if at.elapsed() < STATUS_TTL {
            return ok;
        }
    }
    let ok = ask_status();
    *cache = Some((Instant::now(), ok));
    ok
}

pub fn forget_status() {
    *STATUS.lock().unwrap() = None;
}

fn ask_status() -> bool {
    let Some(exe) = claude_bin() else { return false };
    let Ok(out) = Command::new(&exe).args(["auth", "status", "--json"]).stdin(Stdio::null()).output() else { return false };
    out.status.success()
        && serde_json::from_slice::<serde_json::Value>(&out.stdout).ok().and_then(|v| v.get("loggedIn").and_then(|b| b.as_bool())) == Some(true)
}
