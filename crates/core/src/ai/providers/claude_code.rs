//! Claude Code: the user's own installed and signed-in `claude`, run as is, so the work goes on their Claude plan
//! (rule 9). The prompt goes in on stdin, the system prompt as a flag, the answer comes back as stream-json events.
//! No tools, no MCP servers, an empty temporary folder: it cannot touch the user's files, and their session list
//! stays clean. The app reads nothing of the sign-in (only `claude auth status`).

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::ai::{AiError, Chat, Image, Info, Msg, Result, prompts};
use crate::claude::{claude_bin, forget_status};
use crate::settings::Provider;
use crate::tr;

const ANSWER_TIMEOUT: Duration = Duration::from_secs(1800); // an audit part on Opus can take minutes

pub static INFO: Info = Info {
    category: "claude_code",
    default_model: "sonnet",
    supported_models: &["sonnet", "opus", "haiku"],
    can_transcribe_audio: false,
    can_see_images: false,
    can_watch_video: false,
    max_context_tokens: 200_000,
    default_context_tokens: 128_000,
};

pub struct ClaudeCode {
    pub model: String,
}

fn explain(message: &str) -> String {
    let low = message.to_lowercase();
    if ["/login", "not logged in", "authenticat", "oauth"].iter().any(|k| low.contains(k)) {
        forget_status();
        return tr!("ai.claude_code_login");
    }
    tr!("ai.claude_code_error", error = message.trim().chars().take(300).collect::<String>())
}

/// The answer's text from stream-json lines: text deltas as they come, or the final result when none came.
pub fn stream_text(lines: impl Iterator<Item = String>, on_piece: &mut dyn FnMut(&str)) -> Result<()> {
    let mut emitted = false;
    for line in lines {
        let line = line.trim();
        if !line.starts_with('{') {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(line) else { continue };
        match event["type"].as_str() {
            Some("stream_event") => {
                let delta = &event["event"]["delta"];
                if delta["type"] == "text_delta"
                    && let Some(t) = delta["text"].as_str().filter(|t| !t.is_empty()) {
                        emitted = true;
                        on_piece(t);
                    }
            }
            Some("result") => {
                let text = event["result"].as_str().unwrap_or("");
                let subtype = event["subtype"].as_str();
                if event["is_error"] == true || !matches!(subtype, None | Some("success")) {
                    return Err(AiError::Other(explain(if text.is_empty() { subtype.unwrap_or("") } else { text })));
                }
                if !emitted && !text.is_empty() {
                    on_piece(text);
                }
                return Ok(());
            }
            _ => {}
        }
    }
    if emitted { Ok(()) } else { Err(AiError::Other(tr!("ai.claude_code_error", error = tr!("ai.claude_code_empty")))) }
}

impl ClaudeCode {
    fn run(&self, prompt: &str, system: &str, on_piece: &mut dyn FnMut(&str)) -> Result<()> {
        let exe = claude_bin().ok_or_else(|| AiError::Other(tr!("ai.claude_code_missing")))?;
        let cwd = std::env::temp_dir().join(format!("lecture-studio-claude-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&cwd)?;
        let mut cmd = Command::new(&exe);
        cmd.args(["-p", "--output-format", "stream-json", "--verbose", "--include-partial-messages", "--model", &self.model, "--tools", "", "--strict-mcp-config", "--no-session-persistence", "--disable-slash-commands"]);
        if !system.is_empty() {
            cmd.args(["--system-prompt", system]);
        }
        // the app's own Anthropic key must not turn the user's plan into API billing
        cmd.env_remove("ANTHROPIC_API_KEY").env_remove("ANTHROPIC_AUTH_TOKEN");
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut dirs = vec![exe.parent().map(|p| p.to_path_buf()).unwrap_or_default()];
        dirs.extend(std::env::split_paths(&path));
        cmd.env("PATH", std::env::join_paths(dirs).unwrap_or(path));
        cmd.current_dir(&cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let result = (|| {
            let mut child = cmd.spawn().map_err(|e| AiError::Other(tr!("ai.claude_code_error", error = e.to_string())))?;
            let mut stdin = child.stdin.take().unwrap();
            let prompt = prompt.to_string();
            let writer = std::thread::spawn(move || {
                let _ = stdin.write_all(prompt.as_bytes());
            });
            let stderr = child.stderr.take().unwrap();
            let err_reader = std::thread::spawn(move || {
                let mut s = String::new();
                let _ = std::io::Read::read_to_string(&mut BufReader::new(stderr), &mut s);
                s
            });
            // a watchdog stops a `claude` that runs past the timeout
            let done = Arc::new(AtomicBool::new(false));
            let timed_out = Arc::new(AtomicBool::new(false));
            let pid = child.id();
            {
                let (done, timed_out) = (done.clone(), timed_out.clone());
                std::thread::spawn(move || {
                    let start = Instant::now();
                    while !done.load(Ordering::Relaxed) {
                        if start.elapsed() > ANSWER_TIMEOUT {
                            timed_out.store(true, Ordering::Relaxed);
                            crate::proc::kill(pid);
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(500));
                    }
                });
            }
            let stdout = child.stdout.take().unwrap();
            let lines = BufReader::new(stdout).lines().map_while(|l| l.ok());
            let parsed = stream_text(lines, on_piece);
            done.store(true, Ordering::Relaxed);
            let _ = writer.join();
            if parsed.is_ok() {
                let _ = child.kill(); // the result event is the last one
            }
            let status = child.wait();
            let stderr = err_reader.join().unwrap_or_default();
            if timed_out.load(Ordering::Relaxed) {
                return Err(AiError::Other(tr!("ai.claude_code_timeout", minutes = ANSWER_TIMEOUT.as_secs() / 60)));
            }
            match parsed {
                Err(_) if status.as_ref().is_ok_and(|s| !s.success()) && !stderr.trim().is_empty() => Err(AiError::Other(explain(&stderr))),
                other => other,
            }
        })();
        let _ = std::fs::remove_dir_all(&cwd);
        result
    }
}

impl Chat for ClaudeCode {
    fn provider(&self) -> Provider {
        Provider::ClaudeCode
    }
    fn model(&self) -> &str {
        &self.model
    }

    fn chat(&self, messages: &[Msg], system: &str, _t: f64, _i: &[Image]) -> Result<String> {
        let mut out = String::new();
        self.run(&prompts::conversation_prompt(messages), system, &mut |p| out.push_str(p))?;
        Ok(out)
    }

    fn stream_chat(&self, messages: &[Msg], system: &str, _t: f64, _i: &[Image], on_piece: &mut dyn FnMut(&str)) -> Result<()> {
        self.run(&prompts::conversation_prompt(messages), system, on_piece)
    }
}
