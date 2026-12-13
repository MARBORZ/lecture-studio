//! Process-wide constants. Everything the user can change lives in settings.

use std::path::PathBuf;
use std::sync::OnceLock;

pub const APP_NAME: &str = "Lecture Studio";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPO_URL: &str = "https://github.com/MARBORZ/lecture-studio";
pub const FEEDBACK_URL: &str = "https://lecture-studio-feedback-relay.vercel.app/api/feedback";

/// The app window's server: a fixed port, so the window's origin (and its localStorage) stays the same across launches.
pub const DEFAULT_PORT: u16 = 47_613;

/// Machine-local home: settings.json, logs, state. The same folder the Python app uses, so nothing moves.
pub fn app_home() -> &'static PathBuf {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        if let Some(home) = std::env::var_os("LECTURE_STUDIO_HOME") {
            return PathBuf::from(home);
        }
        default_home()
    })
}

fn default_home() -> PathBuf {
    if cfg!(target_os = "macos") {
        dirs::home_dir().unwrap_or_default().join("Library/Application Support/Lecture Studio")
    } else if cfg!(windows) {
        dirs::config_dir().unwrap_or_default().join("Lecture Studio") // %APPDATA%
    } else {
        dirs::data_dir().unwrap_or_default().join("lecture-studio")
    }
}

pub fn settings_file() -> PathBuf {
    app_home().join("settings.json")
}

pub fn logs_dir() -> PathBuf {
    app_home().join("logs")
}

pub fn state_dir() -> PathBuf {
    app_home().join("state")
}

pub fn feedback_dir() -> PathBuf {
    app_home().join("feedback")
}
