//! /api/system: status and updates. The app updates itself through the Tauri updater (phase 6); until then the check
//! reports the running version with nothing to apply.

use axum::Router;
use axum::extract::Json;
use axum::routing::get;
use ls_core::config;
use serde_json::{Value, json};

pub fn router() -> Router {
    Router::new().route("/api/system/status", get(status)).route("/api/system/update", get(update))
}

async fn status() -> Json<Value> {
    let reasons = ls_core::jobs::busy_reasons();
    Json(json!({ "busy": !reasons.is_empty(), "reasons": reasons, "pid": std::process::id(), "version": config::APP_VERSION, "ffmpeg": ls_core::media::available() }))
}

async fn update() -> Json<Value> {
    Json(json!({
        "current": config::APP_VERSION, "latest": null, "released_at": null, "current_released_at": null,
        "current_prerelease": config::APP_VERSION.contains('-'), "available": false, "mode": "zip", "changes": [],
        "blocked": null, "dirty_files": [], "error": null, "checked_at": null, "url": format!("{}/releases", config::REPO_URL),
        "last": null, "restart_failed": false,
    }))
}
