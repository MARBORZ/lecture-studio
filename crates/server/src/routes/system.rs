//! /api/system: status, shutdown, the update check, "Connect Claude" (MCP), "Delete Lecture Studio".

use std::sync::{Mutex, OnceLock};

use axum::Router;
use axum::extract::{Json, Path, Query};
use axum::http::StatusCode;
use axum::routing::get;
use ls_core::{config, jobs, system, tr};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ApiError, ApiResult, blocking};

pub fn router() -> Router {
    Router::new()
        .route("/api/system/status", get(status))
        .route("/api/system/shutdown", axum::routing::post(shutdown))
        .route("/api/system/update", get(update).post(apply_update))
        .route("/api/system/update/discard", axum::routing::post(discard))
        .route("/api/system/mcp", get(mcp))
        .route("/api/system/mcp/{client}", axum::routing::post(mcp_connect).delete(mcp_disconnect))
        .route("/api/system/uninstall", get(uninstall_plan).post(uninstall))
}

type Quit = Box<dyn Fn() + Send + Sync>;
static ON_QUIT: OnceLock<Quit> = OnceLock::new();
/// Shutdown, update and uninstall all end the app: one lock, one busy check.
static SYSTEM: Mutex<()> = Mutex::new(());

/// How the app quits (the window closes, the model is unloaded); without one the process exits.
pub fn set_on_quit(f: Quit) {
    let _ = ON_QUIT.set(f);
}

fn quit_soon() {
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(1200));
        match ON_QUIT.get() {
            Some(f) => f(),
            None => {
                ls_core::whisper::unload();
                std::process::exit(0)
            }
        }
    });
}

fn refuse_if_busy() -> ApiResult<()> {
    let reasons = jobs::busy_reasons();
    if reasons.is_empty() {
        return Ok(());
    }
    Err(ApiError::new(StatusCode::CONFLICT, json!({ "message": tr!("busy.system"), "reasons": reasons })))
}

async fn status() -> Json<Value> {
    let reasons = jobs::busy_reasons();
    Json(json!({ "busy": !reasons.is_empty(), "reasons": reasons, "pid": std::process::id(), "version": config::APP_VERSION, "ffmpeg": ls_core::media::available() }))
}

/// Quit if (and only if) nothing is running. The check and the trigger are atomic.
async fn shutdown() -> ApiResult<Json<Value>> {
    let _guard = SYSTEM.lock().unwrap();
    refuse_if_busy()?;
    quit_soon();
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize, Default)]
struct UpdateQuery {
    #[serde(default)]
    force: bool,
    #[serde(default)]
    reload: bool,
}

async fn update(Query(q): Query<UpdateQuery>) -> ApiResult<Json<Value>> {
    blocking(move || Ok(Json(system::update_check(q.force, q.reload)))).await
}

/// A new version of the app is installed from its release page (this build does not replace itself).
async fn apply_update() -> ApiResult<Json<Value>> {
    let info = blocking(|| Ok(system::update_check(false, false))).await?;
    let detail = if info["available"] == true { tr!("update.blocked", reason = info["url"].as_str().unwrap_or("")) } else { tr!("update.none") };
    Err(ApiError::new(StatusCode::CONFLICT, json!({ "message": detail, "code": if info["available"] == true { "zip" } else { "none" } })))
}

async fn discard() -> ApiResult<Json<Value>> {
    blocking(|| Ok(Json(system::update_check(true, false)))).await
}

async fn mcp() -> ApiResult<Json<Value>> {
    blocking(|| Ok(Json(system::mcp_status()))).await
}

fn client(name: &str) -> ApiResult<bool> {
    match name {
        "desktop" => Ok(true),
        "code" => Ok(false),
        _ => Err(ApiError::unprocessable(format!("unknown client: {name}"))),
    }
}

async fn mcp_connect(Path(name): Path<String>) -> ApiResult<Json<Value>> {
    let desktop = client(&name)?;
    blocking(move || if desktop { system::connect_desktop(true) } else { system::connect_code(true) }.map(Json).map_err(ApiError::bad)).await
}

async fn mcp_disconnect(Path(name): Path<String>) -> ApiResult<Json<Value>> {
    let desktop = client(&name)?;
    blocking(move || if desktop { system::connect_desktop(false) } else { system::connect_code(false) }.map(Json).map_err(ApiError::bad)).await
}

async fn uninstall_plan() -> Json<Value> {
    Json(system::uninstall_plan())
}

#[derive(Deserialize)]
struct UninstallRequest {
    #[serde(default)]
    delete_lessons: bool,
}

async fn uninstall(Json(req): Json<UninstallRequest>) -> ApiResult<Json<Value>> {
    let _guard = SYSTEM.lock().unwrap();
    refuse_if_busy()?;
    let plan = system::uninstall(req.delete_lessons).map_err(|e| ApiError::new(StatusCode::CONFLICT, json!({ "message": e, "code": "failed" })))?;
    quit_soon();
    Ok(Json(json!({ "ok": true, "kept": if req.delete_lessons { Value::Null } else { plan["data_dir"].clone() } })))
}
