//! /api/lessons: list, the full lesson, edits, media for the player (Range), files to download.

use axum::Router;
use axum::body::Body;
use axum::extract::{Json, Path, Query};
use axum::http::Request;
use axum::response::Response;
use axum::routing::get;
use ls_core::models::{Lesson, LessonFull, LessonPatch};
use ls_core::storage::{LessonFiles, Lessons, Projects, artifacts};
use ls_core::tr;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ApiError, ApiResult, blocking};

pub fn router() -> Router {
    Router::new()
        .route("/api/lessons", get(list))
        .route("/api/lessons/{id}", get(full).patch(update).delete(delete))
        .route("/api/lessons/{id}/media/{kind}", get(media))
        .route("/api/lessons/{id}/files/{kind}", get(download))
        .route("/api/lessons/{id}/transcribe", axum::routing::post(transcribe))
}

#[derive(Deserialize, Default)]
struct ListQuery {
    project_id: Option<String>,
    status: Option<String>,
    search: Option<String>,
}

async fn list(Query(q): Query<ListQuery>) -> ApiResult<Json<Vec<Lesson>>> {
    blocking(move || Ok(Json(Lessons::all(q.project_id.as_deref(), q.status.as_deref(), q.search.as_deref())))).await
}

fn lesson(id: &str) -> ApiResult<Lesson> {
    Lessons::get(id).ok_or_else(|| ApiError::not_found(tr!("lesson.not_found")))
}

async fn full(Path(id): Path<String>) -> ApiResult<Json<LessonFull>> {
    blocking(move || Lessons::get_full(&id).map(Json).ok_or_else(|| ApiError::not_found(tr!("lesson.not_found")))).await
}

async fn update(Path(id): Path<String>, Json(p): Json<LessonPatch>) -> ApiResult<Json<Lesson>> {
    p.validate().map_err(ApiError::unprocessable)?;
    blocking(move || {
        if p.project_id.as_deref().is_some_and(|pid| Projects::get(pid).is_none()) {
            return Err(ApiError::bad(tr!("project.not_found")));
        }
        Lessons::patch(&id, &p)?.map(Json).ok_or_else(|| ApiError::not_found(tr!("lesson.not_found")))
    })
    .await
}

#[derive(Deserialize)]
struct DeleteQuery {
    #[serde(default = "yes")]
    delete_files: bool,
}

fn yes() -> bool {
    true
}

async fn delete(Path(id): Path<String>, Query(q): Query<DeleteQuery>) -> ApiResult<Json<Value>> {
    blocking(move || if Lessons::delete(&id, q.delete_files)? { Ok(Json(json!({ "ok": true }))) } else { Err(ApiError::not_found(tr!("lesson.not_found"))) }).await
}

async fn media(Path((id, kind)): Path<(String, String)>, req: Request<Body>) -> ApiResult<Response> {
    if kind != "audio" && kind != "video" {
        return Err(ApiError::unprocessable("kind: audio | video"));
    }
    let path = blocking(move || {
        let l = lesson(&id)?;
        LessonFiles::media(&l, kind == "video").ok_or_else(|| ApiError::not_found(tr!("file.not_found")))
    })
    .await?;
    let own = path.file_name().is_some_and(|n| n == artifacts::AUDIO || n == artifacts::VIDEO);
    let mime = if own { artifacts::download(if path.ends_with(artifacts::VIDEO) { "video" } else { "audio" }).map(|d| d.1) } else { None };
    Ok(super::send_file(&path, mime, None, req).await)
}

async fn download(Path((id, kind)): Path<(String, String)>, req: Request<Body>) -> ApiResult<Response> {
    let (file, mime) = artifacts::download(&kind).ok_or_else(|| ApiError::bad(tr!("file.unknown_kind")))?;
    let (path, name, own) = blocking(move || {
        let l = lesson(&id)?;
        let path = match kind.as_str() {
            "audio" | "video" => LessonFiles::media(&l, kind == "video"),
            _ => Some(LessonFiles::dir(&l.job_id).join(file)),
        }
        .filter(|p| p.is_file())
        .ok_or_else(|| ApiError::not_found(tr!("file.not_yet")))?;
        let ext = if kind == "audit" { "md".into() } else { path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default() };
        let own = path.file_name().is_some_and(|n| n == file);
        Ok((path, format!("{}.{ext}", ls_core::fs::sanitize_filename(&l.title, "lesson")), own))
    })
    .await?;
    // the lesson's own file has a known type; an original recording's is guessed from its extension
    Ok(super::send_file(&path, own.then_some(mime), Some(&name), req).await)
}

#[derive(Deserialize)]
struct TranscribeRequest {
    #[serde(default = "whisper")]
    transcriber: String,
}

fn whisper() -> String {
    "whisper".into()
}

/// Recognize speech again from the lesson's clean audio; the media is kept.
async fn transcribe(Path(id): Path<String>, Json(req): Json<TranscribeRequest>) -> ApiResult<Json<ls_core::jobs::Job>> {
    blocking(move || {
        let l = lesson(&id)?;
        if LessonFiles::media(&l, false).is_none() {
            return Err(ApiError::bad(tr!("lesson.no_audio")));
        }
        let mut defaults = serde_json::to_value(ls_core::settings::store::get().pipeline).unwrap();
        defaults["transcriber"] = json!(req.transcriber);
        defaults["video"] = json!("none");
        defaults["project_id"] = json!(l.project_id);
        let options = ls_core::pipeline::JobOptions::from_value(defaults);
        ls_core::pipeline::start_transcription(l, options).map(Json).map_err(|e| ApiError::new(axum::http::StatusCode::TOO_MANY_REQUESTS, e))
    })
    .await
}
