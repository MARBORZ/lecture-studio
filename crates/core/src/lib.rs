//! Lecture Studio core: everything that is not HTTP or windows. Reads and writes the same files as the Python app.

pub mod ai;
pub mod assistant;
pub mod claude;
pub mod compute;
pub mod config;
pub mod covers;
pub mod diary;
pub mod export;
pub mod feedback;
pub mod fs;
pub mod hotkeys;
pub mod i18n;
pub mod jobs;
pub mod mcp;
pub mod media;
pub mod models;
pub mod models_store;
pub mod pipeline;
pub mod proc;
pub mod settings;
pub mod storage;
pub mod system;
pub mod timeline;
pub mod transcripts;
pub mod vad;
pub mod videos;
pub mod whisper;

/// Housekeeping once per start, in the background: abandoned uploads and feedback drafts, the feedback outbox,
/// MCP entries that still point at an older install (only from the installed app: `repair_mcp`).
pub fn startup(repair_mcp: bool) {
    std::thread::spawn(move || {
        let n = assistant::attachments::cleanup_orphans();
        if n > 0 {
            tracing::info!("Removed {n} abandoned chat uploads");
        }
        feedback::cleanup();
        if repair_mcp {
            system::repair_mcp_entries();
        }
        let sent = feedback::flush();
        if sent > 0 {
            tracing::info!("Delivered {sent} queued feedback reports");
        }
    });
}
