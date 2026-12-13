//! The app itself: "Connect Claude" (this app's MCP server in the user's Claude Desktop / Claude Code), the update
//! check against GitHub releases, and "Delete Lecture Studio".

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::claude::claude_bin;
use crate::fs::{read_json, write_json};
use crate::settings::store;
use crate::{config, tr};

pub const MCP_NAME: &str = "lecture-studio";

// ---------------------------------------------------------------- Connect Claude

pub fn desktop_config() -> PathBuf {
    if let Some(p) = std::env::var_os("LECTURE_STUDIO_CLAUDE_DESKTOP_CONFIG") {
        return PathBuf::from(p);
    }
    let home = dirs::home_dir().unwrap_or_default();
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Claude/claude_desktop_config.json")
    } else if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or(home).join("Claude").join("claude_desktop_config.json")
    } else {
        home.join(".config/Claude/claude_desktop_config.json")
    }
}

pub fn code_config() -> PathBuf {
    std::env::var_os("LECTURE_STUDIO_CLAUDE_CODE_CONFIG").map(PathBuf::from).unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".claude.json"))
}

/// How a client starts the MCP server: this very app with --mcp (a full path: GUI apps have a short PATH).
pub fn server_entry() -> Value {
    let exe = std::env::current_exe().unwrap_or_default();
    json!({ "command": exe, "args": ["--mcp"] })
}

fn connected(file: &Path) -> bool {
    read_json::<Value>(file).and_then(|v| v.get("mcpServers").and_then(|m| m.get(MCP_NAME)).cloned()).is_some()
}

pub fn mcp_status() -> Value {
    let d = desktop_config();
    let c = code_config();
    json!({
        "desktop": { "available": d.parent().is_some_and(|p| p.is_dir()), "connected": connected(&d), "where": d },
        "code": { "available": claude_bin().is_some(), "connected": connected(&c), "where": c },
    })
}

/// Our entry in Claude Desktop's config: merged, the rest of the file is kept, a .bak first.
pub fn connect_desktop(connect: bool) -> Result<Value, String> {
    let path = desktop_config();
    if connect && !path.parent().is_some_and(|p| p.is_dir()) {
        return Err(tr!("mcp.no_desktop"));
    }
    let mut data: Value = if path.is_file() { read_json(&path).ok_or_else(|| tr!("mcp.bad_config", path = path.display()))? } else { json!({}) };
    if !data.is_object() {
        return Err(tr!("mcp.bad_config", path = path.display()));
    }
    let has = data.get("mcpServers").and_then(|m| m.get(MCP_NAME)).is_some();
    if !connect && !has {
        return Ok(mcp_status());
    }
    if path.is_file() {
        let _ = std::fs::copy(&path, path.with_extension("json.bak"));
    }
    let servers = data.as_object_mut().unwrap().entry("mcpServers").or_insert_with(|| json!({}));
    if !servers.is_object() {
        *servers = json!({});
    }
    if connect {
        servers[MCP_NAME] = server_entry();
    } else {
        servers.as_object_mut().unwrap().remove(MCP_NAME);
    }
    write_json(&path, &data).map_err(|e| e.to_string())?;
    Ok(mcp_status())
}

fn claude_cli(args: &[&str]) -> Result<(), String> {
    let exe = claude_bin().ok_or_else(|| tr!("mcp.no_code"))?;
    let out = crate::proc::command(&exe).arg("mcp").args(args).stdin(std::process::Stdio::null()).output().map_err(|e| tr!("mcp.cli_failed", error = e))?;
    if !out.status.success() {
        let msg = if out.stderr.is_empty() { out.stdout } else { out.stderr };
        return Err(tr!("mcp.cli_failed", error = String::from_utf8_lossy(&msg).trim().chars().take(300).collect::<String>()));
    }
    Ok(())
}

/// `claude mcp add --scope user lecture-studio -- <app> --mcp` (replaced when there: the app may have moved).
pub fn connect_code(connect: bool) -> Result<Value, String> {
    if connected(&code_config()) {
        claude_cli(&["remove", "--scope", "user", MCP_NAME])?;
    }
    if connect {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        claude_cli(&["add", "--scope", "user", MCP_NAME, "--", &exe.to_string_lossy(), "--mcp"])?;
    }
    Ok(mcp_status())
}

/// An entry that still starts the old Python server (removed with the old version) now starts this app.
pub fn repair_mcp_entries() {
    // the Python server of older versions, or a program that is no longer there (the app moved or was replaced)
    let stale = |v: &Value| {
        let python = v.get("args").and_then(|a| a.as_array()).is_some_and(|a| a.iter().any(|x| x.as_str().is_some_and(|s| s.ends_with("mcp_server.py"))));
        let gone = v.get("command").and_then(|c| c.as_str()).is_some_and(|c| Path::new(c).is_absolute() && !Path::new(c).exists());
        python || gone
    };
    let d = desktop_config();
    if read_json::<Value>(&d).and_then(|v| v.get("mcpServers").and_then(|m| m.get(MCP_NAME)).cloned()).is_some_and(|e| stale(&e)) {
        let _ = connect_desktop(true);
    }
    if read_json::<Value>(&code_config()).and_then(|v| v.get("mcpServers").and_then(|m| m.get(MCP_NAME)).cloned()).is_some_and(|e| stale(&e)) {
        let _ = connect_code(true);
    }
}

// ---------------------------------------------------------------- updates

/// (major, minor, patch, stable?, pre-release number) — "1.0.0-alpha.22" < "1.0.0-beta.1" < "1.0.0".
pub fn parse_version(tag: &str) -> Option<(u64, u64, u64, u8, u8, u64)> {
    let t = tag.trim().trim_start_matches('v');
    let (core, pre) = t.split_once('-').map(|(c, p)| (c, Some(p))).unwrap_or((t, None));
    let mut nums = core.split('.').map(|n| n.parse::<u64>());
    let (a, b, c) = (nums.next()?.ok()?, nums.next()?.ok()?, nums.next().unwrap_or(Ok(0)).ok()?);
    Some(match pre {
        None => (a, b, c, 1, 0, 0),
        Some(p) => {
            let (kind, n) = p.split_once('.').unwrap_or((p, "0"));
            let rank = match kind {
                "alpha" => 0,
                "beta" => 1,
                "rc" => 2,
                _ => return None,
            };
            (a, b, c, 0, rank, n.parse().ok()?)
        }
    })
}

static UPDATE_CACHE: Mutex<Option<(Instant, Value)>> = Mutex::new(None);

fn base_info() -> Value {
    json!({
        "current": config::APP_VERSION, "latest": null, "released_at": null, "current_released_at": null,
        "current_prerelease": config::APP_VERSION.contains('-'), "available": false, "mode": "zip", "changes": [],
        "blocked": null, "dirty_files": [], "error": null, "checked_at": null, "url": format!("{}/releases", config::REPO_URL),
        "last": null, "restart_failed": false,
    })
}

/// Newest GitHub release vs the running version (an hour's cache; force asks now). A newer one is downloaded by hand.
pub fn update_check(force: bool, reload: bool) -> Value {
    let ttl = Duration::from_secs(if reload { 30 } else { 3600 });
    if !force
        && let Some((at, v)) = UPDATE_CACHE.lock().unwrap().as_ref()
            && at.elapsed() < ttl {
                return v.clone();
            }
    let mut info = base_info();
    let api = config::REPO_URL.replace("https://github.com/", "https://api.github.com/repos/") + "/releases?per_page=50";
    let result = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .and_then(|c| c.get(api).header("Accept", "application/vnd.github+json").header("User-Agent", "lecture-studio").send())
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.json::<Vec<Value>>());
    match result {
        Err(e) => info["error"] = json!(e.to_string().chars().take(500).collect::<String>()),
        Ok(releases) => {
            let pre = store::get().beta_updates || config::APP_VERSION.contains('-');
            let current = parse_version(config::APP_VERSION);
            let newest = releases
                .iter()
                .filter(|r| r["draft"] != true)
                .filter_map(|r| Some((parse_version(r["tag_name"].as_str()?)?, r)))
                .filter(|(v, _)| pre || v.3 == 1)
                .max_by_key(|(v, _)| *v);
            if let Some(r) = releases.iter().find(|r| r["tag_name"].as_str().and_then(parse_version) == current) {
                info["current_released_at"] = r["published_at"].clone();
            }
            if let (Some((v, r)), Some(cur)) = (newest, current)
                && v > cur {
                    info["url"] = r["html_url"].clone();
                    info["latest"] = json!(r["tag_name"].as_str().unwrap_or("").trim_start_matches('v'));
                    info["released_at"] = r["published_at"].clone();
                    info["available"] = json!(true);
                    info["blocked"] = json!("zip");
                    let changes: Vec<String> = r["body"].as_str().unwrap_or("").lines().map(str::trim).filter(|l| l.starts_with("- ") || l.starts_with("* ")).map(|l| l[2..].to_string()).take(30).collect();
                    info["changes"] = json!(changes);
                }
        }
    }
    info["checked_at"] = json!(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs_f64());
    *UPDATE_CACHE.lock().unwrap() = Some((Instant::now(), info.clone()));
    info
}

// ---------------------------------------------------------------- uninstall

/// The installed app: the .app bundle on macOS, the install folder elsewhere.
pub fn app_dir() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app")).map(Path::to_path_buf).unwrap_or_else(|| exe.parent().map(Path::to_path_buf).unwrap_or_default())
}

pub fn uninstaller() -> Option<PathBuf> {
    if cfg!(windows) {
        let u = app_dir().join("uninstall.exe");
        return u.is_file().then_some(u);
    }
    None
}

pub fn uninstall_plan() -> Value {
    let app = app_dir();
    let home = config::app_home();
    let data = store::paths().data_dir;
    let inside = data.starts_with(&app) || data.starts_with(home);
    json!({
        "app_dir": app, "settings_dir": home, "data_dir": data, "lessons_inside": inside, "blocked": null, "git_files": [],
        "reinstall": "setup", "repo_url": config::REPO_URL, "setup": "",
        "uninstaller": uninstaller().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
    })
}

/// Into the Trash where there is one (the user can still get it back), else deleted.
fn discard(path: &Path) -> std::io::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let home = dirs::home_dir().unwrap_or_default();
    if path == home || path.parent().is_none() {
        return Err(std::io::Error::other(tr!("uninstall.unsafe", path = path.display())));
    }
    if cfg!(target_os = "macos") {
        let trash = home.join(".Trash");
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        if std::fs::rename(path, trash.join(format!("{name} {stamp}"))).is_ok() {
            return Ok(());
        }
    }
    if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) }
}

/// Remove the app, its settings (keys, logs, models) and, when asked, the lessons. On Windows the installer's own
/// uninstaller runs after this process exits.
pub fn uninstall(delete_lessons: bool) -> Result<Value, String> {
    let plan = uninstall_plan();
    let data = store::paths().data_dir;
    if delete_lessons {
        discard(&data).map_err(|e| e.to_string())?;
    }
    if let Some(u) = uninstaller() {
        crate::proc::command(u).arg("/S").spawn().map_err(|e| e.to_string())?;
    } else {
        discard(&app_dir()).map_err(|e| e.to_string())?;
    }
    discard(config::app_home()).map_err(|e| e.to_string())?;
    Ok(plan)
}

#[cfg(test)]
mod tests {
    #[test]
    fn versions_order() {
        let v = super::parse_version;
        assert!(v("v1.0.0-alpha.22") < v("1.0.0-alpha.23"));
        assert!(v("1.0.0-alpha.23") < v("1.0.0-beta.1"));
        assert!(v("1.0.0-rc.2") < v("1.0.0"));
        assert!(v("1.0.0") < v("1.0.1"));
    }
}
