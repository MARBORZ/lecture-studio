//! /api/jobs and uploads: start processing (an uploaded file or a path on disk), the live list and its stream, cancel,
//! history; /api/media/inspect for the Studio's file check.

use std::convert::Infallible;
use std::path::PathBuf;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Json, Path, Query};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::{get, post, put};
use futures::{Stream, StreamExt};
use ls_core::jobs::{self, Job};
use ls_core::media;
use ls_core::pipeline::{self, JobOptions};
use ls_core::settings::{self, store};
use ls_core::storage::{LibraryDb, Projects};
use ls_core::tr;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use crate::error::{ApiError, ApiResult, blocking};

pub fn router() -> Router {
    Router::new()
        .route("/api/uploads/{filename}", put(upload))
        .route("/api/media/inspect", post(inspect))
        .route("/api/jobs", get(list).post(start))
        .route("/api/jobs/clear-finished", post(clear_finished))
        .route("/api/jobs/history", get(history).delete(clear_history))
        .route("/api/jobs/stream", get(stream))
        .route("/api/jobs/{id}", get(get_job))
        .route("/api/jobs/{id}/cancel", post(cancel))
}

fn upload_path(upload_id: &str) -> ApiResult<PathBuf> {
    let ok = regex::Regex::new(r"^[a-f0-9]{12}\.[A-Za-z0-9]{1,6}$").unwrap().is_match(upload_id);
    if !ok {
        return Err(ApiError::bad(tr!("upload.bad_id")));
    }
    Ok(store::paths().temp().join(format!("upload_{upload_id}")))
}

/// Raw streamed upload of a recording (the body is the file); a cancelled or broken upload leaves nothing behind.
async fn upload(Path(filename): Path<String>, body: Body) -> ApiResult<Json<Value>> {
    let suffix = regex::Regex::new(r"\.([A-Za-z0-9]{1,6})$").unwrap().captures(&filename).map(|c| c[1].to_string()).unwrap_or_else(|| "mp4".into());
    let upload_id = format!("{}.{suffix}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let dest = upload_path(&upload_id)?;
    let _activity = jobs::uploading();
    if let Some(d) = dest.parent() {
        tokio::fs::create_dir_all(d).await?;
    }
    let mut file = tokio::fs::File::create(&dest).await?;
    let mut size: u64 = 0;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(c) => c,
            Err(e) => {
                let _ = tokio::fs::remove_file(&dest).await;
                return Err(ApiError::bad(e.to_string()));
            }
        };
        size += chunk.len() as u64;
        if let Err(e) = file.write_all(&chunk).await {
            let _ = tokio::fs::remove_file(&dest).await;
            return Err(e.into());
        }
    }
    file.flush().await?;
    if size == 0 {
        let _ = tokio::fs::remove_file(&dest).await;
        return Err(ApiError::bad(tr!("file.empty")));
    }
    Ok(Json(json!({ "upload_id": upload_id, "size": size })))
}

#[derive(Deserialize)]
struct InspectRequest {
    path: String,
}

async fn inspect(Json(req): Json<InspectRequest>) -> ApiResult<Json<Value>> {
    blocking(move || {
        let path = PathBuf::from(settings::expand(&req.path));
        if !path.is_file() {
            return Err(ApiError::bad(tr!("file.not_found_path", path = path.display())));
        }
        let duration = media::check_input(&path).map_err(|e| ApiError::bad(e.to_string()))?;
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) as f64 / 1048576.0;
        Ok(Json(json!({
            "duration_sec": (duration * 100.0).round() / 100.0,
            "size_mb": (size * 10.0).round() / 10.0,
            "has_video": media::probe_video(&path).is_some(),
            "playback_problem": media::browser_playback_problem(&path),
        })))
    })
    .await
}

#[derive(Deserialize)]
struct StartJob {
    options: Value,
    upload_id: Option<String>,
}

async fn start(Json(req): Json<StartJob>) -> ApiResult<Json<Job>> {
    blocking(move || {
        let options = JobOptions::from_value(req.options);
        if Projects::get(&options.project_id).is_none() {
            return Err(ApiError::bad(tr!("project.not_found")));
        }
        let (media_path, uploaded) = if let Some(id) = req.upload_id.filter(|i| !i.is_empty()) {
            let p = upload_path(&id)?;
            if !p.is_file() {
                return Err(ApiError::bad(tr!("upload.missing")));
            }
            (p, true)
        } else if let Some(local) = options.local_path.clone().filter(|p| !p.is_empty()) {
            let p = PathBuf::from(settings::expand(&local));
            if !p.is_file() {
                return Err(ApiError::bad(tr!("file.not_found_path", path = p.display())));
            }
            (p, false)
        } else {
            return Err(ApiError::bad(tr!("job.need_file")));
        };
        // refuse at once (no job, no queue) what the pipeline would fail on
        media::check_input(&media_path).map_err(|e| ApiError::bad(e.to_string()))?;
        let job = pipeline::start_processing(options, media_path.clone(), uploaded).map_err(|e| ApiError::new(axum::http::StatusCode::TOO_MANY_REQUESTS, e))?;
        if !uploaded {
            ls_core::videos::mark_used(&media_path); // a file from the Videos tab is now taken
        }
        Ok(Json(job))
    })
    .await
}

async fn list() -> Json<Vec<Job>> {
    Json(jobs::list())
}

async fn get_job(Path(id): Path<String>) -> ApiResult<Json<Job>> {
    jobs::get(&id).map(Json).ok_or_else(|| ApiError::not_found(tr!("job.not_found")))
}

async fn cancel(Path(id): Path<String>) -> ApiResult<Json<Value>> {
    if jobs::request_cancel(&id) { Ok(Json(json!({ "ok": true }))) } else { Err(ApiError::not_found(tr!("job.active_not_found"))) }
}

async fn clear_finished() -> Json<Value> {
    Json(json!({ "cleared": jobs::clear_finished() }))
}

#[derive(Deserialize)]
struct Page {
    page: Option<usize>,
    size: Option<usize>,
}

async fn history(Query(p): Query<Page>) -> Json<Value> {
    Json(jobs::history(p.page.unwrap_or(1), p.size.unwrap_or(20)))
}

async fn clear_history() -> Json<Value> {
    jobs::clear_history();
    Json(json!({ "ok": true }))
}

/// Server-sent events: the job list when it changes ("data"), "library" when another process changed the library.
async fn stream() -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let events = async_stream::stream! {
        let mut last = String::new();
        let mut signal = tokio::task::spawn_blocking(LibraryDb::change_signal).await.unwrap_or_default();
        loop {
            let payload = serde_json::to_string(&jobs::list()).unwrap_or_else(|_| "[]".into());
            if payload != last {
                last = payload.clone();
                yield Ok(Event::default().data(payload));
            }
            let changed = tokio::task::spawn_blocking(LibraryDb::change_signal).await.unwrap_or_default();
            if changed != signal {
                signal = changed.clone();
                yield Ok(Event::default().event("library").data(changed));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };
    Sse::new(events).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("ping"))
}
