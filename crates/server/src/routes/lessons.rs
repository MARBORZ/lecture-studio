//! /api/lessons: list, the full lesson, edits, media for the player (Range), files to download.

use axum::Router;
use axum::body::Body;
use axum::extract::{Json, Path, Query};
use axum::http::Request;
use axum::response::Response;
use axum::routing::{get, post};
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
        .route("/api/lessons/{id}/transcribe", post(transcribe))
        .route("/api/lessons/{id}/export", post(export))
        .route("/api/lessons/{id}/audit", post(audit))
        .route("/api/lessons/{id}/drop-video", post(drop_video))
        .route("/api/lessons/{id}/relink", post(relink))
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

#[derive(Deserialize, Default)]
struct ExportRequest {
    target_dir: Option<String>,
    title: Option<String>,
}

async fn export(Path(id): Path<String>, body: Option<Json<ExportRequest>>) -> ApiResult<Json<Value>> {
    let req = body.map(|b| b.0).unwrap_or_default();
    blocking(move || ls_core::export::export_lesson(&id, req.target_dir.as_deref(), req.title.as_deref()).map(Json).map_err(ApiError::bad)).await
}

#[derive(Deserialize)]
struct AuditRequest {
    provider: Option<String>,
    #[serde(default = "srt")]
    audit_mode: String,
    #[serde(default = "transcript")]
    source: String,
    #[serde(default = "interface")]
    language: String,
}

fn srt() -> String {
    "srt_timecodes".into()
}
fn transcript() -> String {
    "transcript".into()
}
fn interface() -> String {
    "interface".into()
}

/// Write the audit again (another provider, mode, language, or from the video with Gemini).
async fn audit(Path(id): Path<String>, Json(req): Json<AuditRequest>) -> ApiResult<Json<ls_core::jobs::Job>> {
    blocking(move || {
        let l = lesson(&id)?;
        let provider = match req.provider.filter(|p| !p.is_empty()) {
            Some(p) => ls_core::ai::parse_provider(&p).map_err(ApiError::bad)?,
            None => ls_core::settings::store::get().ai.assistant_provider,
        };
        if req.source == "video" {
            if provider != ls_core::settings::Provider::Gemini {
                return Err(ApiError::bad(tr!("audit.video_gemini_only")));
            }
            if LessonFiles::media(&l, true).is_none() {
                return Err(ApiError::bad(tr!("lesson.no_video")));
            }
        } else if !l.has_transcription {
            return Err(ApiError::bad(tr!("lesson.no_transcript")));
        }
        if !ls_core::ai::configured(provider) {
            return Err(ApiError::bad(ls_core::ai::not_configured(provider)));
        }
        let options = ls_core::pipeline::JobOptions::from_value(json!({
            "audit": provider.as_str(), "audit_mode": req.audit_mode, "audit_source": req.source, "video": "clean",
            "output_language": req.language, "project_id": l.project_id,
        }));
        ls_core::pipeline::start_audit(l, options).map(Json).map_err(|e| ApiError::new(axum::http::StatusCode::TOO_MANY_REQUESTS, e))
    })
    .await
}

/// Keep the sound, free the space: the lesson becomes an audio lesson (same timeline, transcript and audit). A file
/// of the user's own (Eco, an absolute path) is never deleted: the lesson just stops showing its picture.
async fn drop_video(Path(id): Path<String>) -> ApiResult<Json<Lesson>> {
    blocking(move || {
        let mut l = lesson(&id)?;
        let folder = LessonFiles::dir(&l.job_id);
        let _ = std::fs::remove_file(folder.join(artifacts::VIDEO));
        if l.original_kind == ls_core::models::OriginalKind::Video {
            if std::path::Path::new(&l.original_file).is_absolute() {
                l.original_kind = ls_core::models::OriginalKind::Audio;
            } else {
                if let Some(original) = LessonFiles::original(&l).filter(|p| p.is_file()) {
                    if !folder.join(artifacts::AUDIO).is_file() {
                        ls_core::media::encode_mp3(&original, &folder.join(artifacts::AUDIO), "128k").map_err(|e| ApiError::bad(e.to_string()))?;
                    }
                    let _ = std::fs::remove_file(original);
                }
                l.original_file = String::new();
                l.original_kind = ls_core::models::OriginalKind::None;
            }
        }
        Ok(Json(Lessons::save(&l)?))
    })
    .await
}

#[derive(Deserialize)]
struct RelinkRequest {
    path: String,
}

/// Eco: the original was moved or renamed. The file must be the same recording (same length), so timecodes,
/// transcript and audit stay right.
async fn relink(Path(id): Path<String>, Json(req): Json<RelinkRequest>) -> ApiResult<Json<Lesson>> {
    blocking(move || {
        let mut l = lesson(&id)?;
        if l.original_file.is_empty() || !std::path::Path::new(&l.original_file).is_absolute() {
            return Err(ApiError::bad(tr!("lesson.not_linked")));
        }
        let path = std::path::PathBuf::from(ls_core::settings::expand(&req.path));
        if !path.is_file() {
            return Err(ApiError::bad(tr!("file.not_found_path", path = path.display())));
        }
        let duration = ls_core::media::check_input(&path).map_err(|e| ApiError::bad(e.to_string()))?;
        let expected = l.orig_duration_sec;
        if expected > 0.0 && (duration - expected).abs() > (expected * 0.01).max(2.0) {
            return Err(ApiError::bad(tr!("lesson.other_recording", got = format!("{duration:.0}"), expected = format!("{expected:.0}"))));
        }
        l.original_file = path.canonicalize().unwrap_or(path).to_string_lossy().into_owned();
        Ok(Json(Lessons::save(&l)?))
    })
    .await
}
