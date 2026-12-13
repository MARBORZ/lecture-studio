//! /api/projects: notebooks and their covers.

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Json, Path};
use axum::http::{HeaderValue, Request, header};
use axum::response::Response;
use axum::routing::{get, patch};
use ls_core::covers::{self, CoverError};
use ls_core::models::{INBOX_ID, Project, ProjectCreate, ProjectPatch, valid_project_name};
use ls_core::storage::Projects;
use ls_core::tr;
use serde_json::{Value, json};

use crate::error::{ApiError, ApiResult, blocking};

pub fn router() -> Router {
    Router::new()
        .route("/api/projects", get(list).post(create))
        .route("/api/projects/{id}", patch(update).delete(delete))
        .route("/api/projects/{id}/cover", get(get_cover).put(set_cover).delete(delete_cover))
}

async fn list() -> ApiResult<Json<Vec<Project>>> {
    blocking(|| Ok(Json(Projects::all()))).await
}

async fn create(Json(data): Json<ProjectCreate>) -> ApiResult<Json<Project>> {
    if !valid_project_name(&data.name) {
        return Err(ApiError::unprocessable("name: 1..120 characters"));
    }
    blocking(move || Ok(Json(Projects::create(&data)?))).await
}

async fn update(Path(id): Path<String>, Json(p): Json<ProjectPatch>) -> ApiResult<Json<Project>> {
    if p.name.as_deref().is_some_and(|n| !valid_project_name(n)) {
        return Err(ApiError::unprocessable("name: 1..120 characters"));
    }
    blocking(move || Projects::patch(&id, &p)?.map(Json).ok_or_else(|| ApiError::not_found(tr!("project.not_found")))).await
}

async fn delete(Path(id): Path<String>) -> ApiResult<Json<Value>> {
    if id == INBOX_ID {
        return Err(ApiError::bad(tr!("project.inbox_delete")));
    }
    blocking(move || if Projects::delete(&id)? { Ok(Json(json!({ "ok": true }))) } else { Err(ApiError::not_found(tr!("project.not_found"))) }).await
}

fn cover_error(e: CoverError) -> ApiError {
    match e {
        CoverError::NotFound(m) => ApiError::not_found(m),
        CoverError::Invalid(m) if m == tr!("cover.too_big") => ApiError::new(axum::http::StatusCode::PAYLOAD_TOO_LARGE, m),
        CoverError::Invalid(m) => ApiError::bad(m),
        CoverError::Io(e) => e.into(),
    }
}

async fn set_cover(Path(id): Path<String>, body: Bytes) -> ApiResult<Json<Project>> {
    if body.len() > covers::MAX_BYTES {
        return Err(ApiError::new(axum::http::StatusCode::PAYLOAD_TOO_LARGE, tr!("cover.too_big")));
    }
    blocking(move || covers::save(&id, &body).map(Json).map_err(cover_error)).await
}

async fn delete_cover(Path(id): Path<String>) -> ApiResult<Json<Project>> {
    blocking(move || covers::remove(&id).map(Json).map_err(cover_error)).await
}

async fn get_cover(Path(id): Path<String>, req: Request<Body>) -> ApiResult<Response> {
    let (path, mime) = blocking(move || covers::file_for(&id).ok_or_else(|| ApiError::not_found(tr!("cover.none")))).await?;
    let mut res = super::send_file(&path, Some(mime), None, req).await;
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=31536000, immutable"));
    Ok(res)
}
