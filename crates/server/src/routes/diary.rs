//! /api/diary: categories (folders) and Markdown entries.

use axum::Router;
use axum::extract::{Json, Path, Query};
use axum::routing::{get, patch};
use ls_core::diary::{self, Category, DiaryError, Entry, Page};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ApiError, ApiResult, blocking};

pub fn router() -> Router {
    Router::new()
        .route("/api/diary/categories", get(categories).post(create_category))
        .route("/api/diary/categories/{name}", patch(rename_category).delete(delete_category))
        .route("/api/diary/entries", get(entries).post(create_entry))
        .route("/api/diary/entries/{*id}", get(get_entry).put(update_entry).delete(delete_entry))
}

fn err(e: DiaryError) -> ApiError {
    match e {
        DiaryError::Invalid(m) => ApiError::bad(m),
        DiaryError::NotFound(m) => ApiError::not_found(m),
        DiaryError::Io(e) => e.into(),
    }
}

#[derive(Deserialize)]
struct Name {
    name: String,
}

fn check_name(n: &str) -> ApiResult<()> {
    let len = n.chars().count();
    if (1..=60).contains(&len) { Ok(()) } else { Err(ApiError::unprocessable("name: 1..60 characters")) }
}

async fn categories() -> ApiResult<Json<Vec<Category>>> {
    blocking(|| Ok(Json(diary::categories()))).await
}

async fn create_category(Json(req): Json<Name>) -> ApiResult<Json<Category>> {
    check_name(&req.name)?;
    blocking(move || diary::create_category(&req.name).map(Json).map_err(err)).await
}

async fn rename_category(Path(name): Path<String>, Json(req): Json<Name>) -> ApiResult<Json<Category>> {
    check_name(&req.name)?;
    blocking(move || diary::rename_category(&name, &req.name).map(Json).map_err(err)).await
}

async fn delete_category(Path(name): Path<String>) -> ApiResult<Json<Value>> {
    blocking(move || diary::delete_category(&name).map(|moved| Json(json!({ "moved": moved }))).map_err(err)).await
}

#[derive(Deserialize)]
struct EntriesQuery {
    category: Option<String>,
    q: Option<String>,
    after: Option<String>,
    size: Option<usize>,
}

async fn entries(Query(q): Query<EntriesQuery>) -> ApiResult<Json<Page>> {
    blocking(move || diary::page(q.category.as_deref(), q.q.as_deref(), q.after.as_deref(), q.size.unwrap_or(30)).map(Json).map_err(err)).await
}

#[derive(Deserialize)]
struct Create {
    #[serde(default = "inbox")]
    category: String,
    text: String,
}

fn inbox() -> String {
    diary::INBOX.into()
}

async fn create_entry(Json(req): Json<Create>) -> ApiResult<Json<Entry>> {
    let len = req.text.chars().count();
    if !(1..=200_000).contains(&len) {
        return Err(ApiError::unprocessable("text: 1..200000 characters"));
    }
    blocking(move || diary::create(&req.category, &req.text).map(Json).map_err(err)).await
}

async fn get_entry(Path(id): Path<String>) -> ApiResult<Json<Entry>> {
    blocking(move || diary::get(&id).map(Json).map_err(err)).await
}

#[derive(Deserialize)]
struct Update {
    text: Option<String>,
    category: Option<String>,
}

async fn update_entry(Path(id): Path<String>, Json(req): Json<Update>) -> ApiResult<Json<Entry>> {
    if req.text.as_ref().is_some_and(|t| t.chars().count() > 200_000) {
        return Err(ApiError::unprocessable("text: up to 200000 characters"));
    }
    blocking(move || diary::update(&id, req.text.as_deref(), req.category.as_deref()).map(Json).map_err(err)).await
}

async fn delete_entry(Path(id): Path<String>) -> ApiResult<Json<Value>> {
    blocking(move || diary::delete(&id).map(|_| Json(json!({ "ok": true }))).map_err(err)).await
}
