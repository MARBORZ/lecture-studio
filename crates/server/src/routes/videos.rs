//! /api/videos: YouTube search, one video's details, download into the queue, the downloader; /api/feedback.

use axum::Router;
use axum::body::Body;
use axum::extract::{Json, Path, Query};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use ls_core::settings::store;
use ls_core::{feedback, jobs, tr, videos};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ApiError, ApiResult, blocking};

pub fn router() -> Router {
    Router::new()
        .route("/api/videos/search", get(search))
        .route("/api/videos/info", get(info))
        .route("/api/videos/download", post(download))
        .route("/api/videos/downloader", get(downloader))
        .route("/api/videos/downloader/update", post(update_downloader))
        .route("/api/videos/downloads", get(downloads))
        .route("/api/videos/downloads/{name}", delete(delete_download))
        .route("/api/feedback/drafts", post(new_draft))
        .route("/api/feedback/drafts/{id}", delete(discard))
        .route("/api/feedback/drafts/{id}/files/{name}", put(upload_file).delete(delete_file))
        .route("/api/feedback/drafts/{id}/send", post(send))
}

fn gateway(e: String) -> ApiError {
    ApiError::new(StatusCode::BAD_GATEWAY, e)
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
    #[serde(default = "one")]
    page: u32,
}

fn one() -> u32 {
    1
}

async fn search(Query(q): Query<SearchQuery>) -> ApiResult<Json<Value>> {
    blocking(move || videos::search(&q.q, q.page).map(|v| Json(json!(v))).map_err(gateway)).await
}

#[derive(Deserialize)]
struct InfoQuery {
    url: String,
}

async fn info(Query(q): Query<InfoQuery>) -> ApiResult<Json<Value>> {
    blocking(move || videos::info(&q.url).map(Json).map_err(gateway)).await
}

#[derive(Deserialize)]
struct DownloadRequest {
    url: String,
    #[serde(default)]
    title: String,
}

/// Queued like any job (queue full: 429). Refused until the user accepted the one-time rights notice.
async fn download(Json(req): Json<DownloadRequest>) -> ApiResult<Json<Value>> {
    if !store::get().video_terms_accepted {
        return Err(ApiError::new(StatusCode::CONFLICT, json!({ "message": tr!("video.terms_needed"), "code": "terms" })));
    }
    blocking(move || {
        let full = jobs::active().len() >= store::get().queue_limit as usize;
        videos::start_download(&req.url, &req.title).map(|j| Json(json!(j))).map_err(|e| if full { ApiError::new(StatusCode::TOO_MANY_REQUESTS, e) } else { ApiError::bad(e) })
    })
    .await
}

async fn downloader() -> ApiResult<Json<Value>> {
    blocking(|| Ok(Json(videos::downloader()))).await
}

async fn update_downloader() -> ApiResult<Json<Value>> {
    blocking(|| videos::update_downloader().map(Json).map_err(|e| ApiError::new(StatusCode::CONFLICT, e))).await
}

#[derive(Deserialize)]
struct PageQuery {
    #[serde(default = "one_usize")]
    page: usize,
    #[serde(default = "twenty")]
    size: usize,
    #[serde(default)]
    unused: bool,
}

fn one_usize() -> usize {
    1
}
fn twenty() -> usize {
    20
}

async fn downloads(Query(q): Query<PageQuery>) -> ApiResult<Json<Value>> {
    blocking(move || Ok(Json(videos::list_downloads(q.page, q.size, q.unused)))).await
}

async fn delete_download(Path(name): Path<String>) -> ApiResult<Json<Value>> {
    blocking(move || if videos::delete_download(&name) { Ok(Json(json!({ "ok": true }))) } else { Err(ApiError::not_found(tr!("file.not_found"))) }).await
}

// ---------------- feedback ----------------

fn fb(e: feedback::Error) -> ApiError {
    ApiError::bad(e.message())
}

async fn new_draft() -> ApiResult<Json<Value>> {
    blocking(|| Ok(Json(feedback::new_draft()?))).await
}

async fn discard(Path(id): Path<String>) -> ApiResult<Json<Value>> {
    blocking(move || {
        feedback::discard(&id);
        Ok(Json(json!({ "ok": true })))
    })
    .await
}

/// Raw streamed upload, cut off at the per-file / total cap.
async fn upload_file(Path((id, name)): Path<(String, String)>, body: Body) -> ApiResult<Json<Value>> {
    let (dest, cap) = blocking(move || feedback::file_slot(&id, &name).map_err(fb)).await?;
    let _activity = jobs::uploading();
    super::receive(body, &dest, cap, &dest, Some(feedback::too_big())).await?;
    Ok(Json(feedback::file_info(&dest)))
}

async fn delete_file(Path((id, name)): Path<(String, String)>) -> ApiResult<Json<Value>> {
    blocking(move || {
        feedback::remove_file(&id, &name).map_err(fb)?;
        Ok(Json(json!({ "ok": true })))
    })
    .await
}

async fn send(Path(id): Path<String>, Json(form): Json<feedback::SendForm>) -> ApiResult<Response> {
    let result = blocking(move || Ok(feedback::send(&id, form))).await?;
    match result {
        Ok(v) => Ok(Json(v).into_response()),
        Err(feedback::Error::TooSoon(s)) => {
            let mut r = ApiError::new(StatusCode::TOO_MANY_REQUESTS, feedback::Error::TooSoon(s).message()).into_response();
            r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(s));
            Ok(r)
        }
        Err(e) => Err(fb(e)),
    }
}
