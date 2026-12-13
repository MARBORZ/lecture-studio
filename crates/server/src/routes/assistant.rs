//! /api/assistant: threads (a notebook or a lesson), questions (whole or streamed as NDJSON), sessions, attachments.

use axum::Router;
use axum::body::Body;
use axum::extract::{Json, Path, Query, RawQuery};
use axum::http::{Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use ls_core::assistant::{self, AskRequest, Error, attachments, chats};
use ls_core::{jobs, tr};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ApiError, ApiResult, blocking};

pub fn router() -> Router {
    Router::new()
        // attachment routes first: "/attachments/..." must not be read as a "/{kind}/{id}" thread
        .route("/api/assistant/attachments/{name}", put(upload).delete(remove_attachment))
        .route("/api/assistant/attachments/{id}/file", get(download))
        .route("/api/assistant/{kind}/{id}", get(thread).post(ask).delete(delete_thread))
        .route("/api/assistant/{kind}/{id}/stream", post(ask_stream))
        .route("/api/assistant/{kind}/{id}/sessions", post(new_session))
        .route("/api/assistant/{kind}/{id}/sessions/{sid}/active", put(activate))
        .route("/api/assistant/{kind}/{id}/sessions/{sid}", axum::routing::patch(patch_session).delete(delete_session))
        .route("/api/assistant/{kind}/{id}/sessions/{sid}/clear", post(clear))
        .route("/api/assistant/{kind}/{id}/sessions/{sid}/compact", post(compact))
}

fn api(e: Error) -> ApiError {
    match e {
        Error::NotFound(m) => ApiError::not_found(m),
        Error::Bad(m) => ApiError::bad(m),
        Error::Ai(m) => ApiError::new(StatusCode::BAD_GATEWAY, m),
    }
}

#[derive(Deserialize, Default)]
struct SessionQuery {
    #[serde(default)]
    session: String,
}

/// Raw streamed upload of any file; readable formats become text for the model. With `session`, the file goes
/// straight into that session's folder (kept there even if never sent).
async fn upload(Path(name): Path<String>, Query(q): Query<SessionQuery>, body: Body) -> ApiResult<Json<Value>> {
    let session = q.session.clone();
    let (id, dest) = blocking(move || assistant::attachments::new_slot(&name, &session).map_err(api)).await?;
    let _activity = jobs::uploading();
    let folder = dest.parent().unwrap().to_path_buf();
    super::receive(body, &dest, attachments::MAX_BYTES, &folder, None).await?;
    let session = q.session;
    blocking(move || attachments::register(&id, &dest, &session).map(|a| Json(serde_json::to_value(a).unwrap())).map_err(api)).await
}

async fn download(Path(id): Path<String>, req: Request<Body>) -> ApiResult<Response> {
    let att = blocking(move || attachments::find(&id).map_err(api)).await?.ok_or_else(|| ApiError::not_found(tr!("attachment.not_found")))?;
    let path = attachments::file_path(&att).map_err(api)?;
    if !path.is_file() {
        return Err(ApiError::not_found(tr!("attachment.not_found")));
    }
    Ok(super::send_file(&path, Some(&att.mime), Some(&att.name), req).await)
}

/// A draft chip removed: the file goes unless a sent message holds it.
async fn remove_attachment(Path(id): Path<String>, Query(q): Query<SessionQuery>) -> ApiResult<Json<Value>> {
    blocking(move || {
        if q.session.is_empty() {
            if let Some(a) = attachments::get(&id, "").map_err(api)? {
                attachments::remove(&a);
            }
        } else {
            chats::remove_file(&q.session, &id).map_err(api)?;
        }
        Ok(Json(json!({ "ok": true })))
    })
    .await
}

/// ?session=&provider=&sources=a&sources=b (sources repeated; absent = all).
fn view_params(raw: Option<String>) -> (Option<String>, Option<String>, Option<Vec<String>>) {
    let pairs: Vec<(String, String)> = serde_urlencoded::from_str(&raw.unwrap_or_default()).unwrap_or_default();
    let one = |k: &str| pairs.iter().find(|(n, v)| n == k && !v.is_empty()).map(|(_, v)| v.clone());
    let sources: Vec<String> = pairs.iter().filter(|(n, _)| n == "sources").map(|(_, v)| v.clone()).collect();
    (one("session"), one("provider"), (!sources.is_empty()).then_some(sources))
}

async fn thread(Path((kind, id)): Path<(String, String)>, RawQuery(raw): RawQuery) -> ApiResult<Json<Value>> {
    let (session, provider, sources) = view_params(raw);
    blocking(move || assistant::thread(&kind, &id, session.as_deref(), provider.as_deref(), sources.as_deref()).map(Json).map_err(api)).await
}

async fn ask(Path((kind, id)): Path<(String, String)>, Json(req): Json<AskRequest>) -> ApiResult<Json<Value>> {
    blocking(move || assistant::ask(&kind, &id, req).map(Json).map_err(api)).await
}

/// The answer as it is written: NDJSON lines {"type": "delta", "text"}, then {"type": "done", "thread"} or
/// {"type": "error", "detail"}. A question that cannot be asked is refused with 400/404 before the stream starts.
/// Closing the connection does not lose the answer.
async fn ask_stream(Path((kind, id)): Path<(String, String)>, Json(req): Json<AskRequest>) -> ApiResult<Response> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    blocking(move || assistant::ask_events(&kind, &id, req, move |e| {
        let _ = tx.send(e);
    }).map_err(api))
    .await?;
    let lines = async_stream::stream! {
        while let Some(event) = rx.recv().await {
            let last = event["type"] != "delta";
            yield Ok::<_, std::convert::Infallible>(format!("{event}\n"));
            if last {
                break;
            }
        }
    };
    Ok(([(header::CONTENT_TYPE, "application/x-ndjson"), (header::CACHE_CONTROL, "no-store"), (axum::http::HeaderName::from_static("x-accel-buffering"), "no")], Body::from_stream(lines)).into_response())
}

async fn delete_thread(Path((kind, id)): Path<(String, String)>) -> ApiResult<Json<Value>> {
    blocking(move || {
        assistant::check_kind(&kind).map_err(api)?;
        chats::delete_all(&kind, &id).map_err(api)?;
        Ok(Json(json!({ "ok": true })))
    })
    .await
}

async fn new_session(Path((kind, id)): Path<(String, String)>) -> ApiResult<Json<Value>> {
    blocking(move || {
        assistant::check_kind(&kind).map_err(api)?;
        let s = chats::create(&kind, &id).map_err(api)?;
        Ok(Json(serde_json::to_value(assistant::SessionInfo::from(&s)).unwrap()))
    })
    .await
}

async fn activate(Path((kind, id, sid)): Path<(String, String, String)>) -> ApiResult<Json<Value>> {
    blocking(move || {
        chats::activate(&kind, &id, &sid).map_err(api)?;
        Ok(Json(json!({ "ok": true })))
    })
    .await
}

#[derive(Deserialize)]
struct SessionPatch {
    title: Option<String>,
}

async fn patch_session(Path((kind, id, sid)): Path<(String, String, String)>, Json(p): Json<SessionPatch>) -> ApiResult<Json<Value>> {
    if p.title.as_ref().is_some_and(|t| t.chars().count() > 80) {
        return Err(ApiError::unprocessable("title: at most 80 characters"));
    }
    blocking(move || {
        chats::patch(&kind, &id, &sid, p.title).map_err(api)?;
        Ok(Json(json!({ "ok": true })))
    })
    .await
}

/// History, summary and files of one session: the model starts from the sources only.
async fn clear(Path((kind, id, sid)): Path<(String, String, String)>) -> ApiResult<Json<Value>> {
    blocking(move || {
        chats::clear(&kind, &id, &sid).map_err(api)?;
        Ok(Json(json!({ "ok": true })))
    })
    .await
}

#[derive(Deserialize, Default)]
struct CompactRequest {
    provider: Option<String>,
    sources: Option<Vec<String>>,
}

async fn compact(Path((kind, id, sid)): Path<(String, String, String)>, body: Option<Json<CompactRequest>>) -> ApiResult<Json<Value>> {
    let req = body.map(|b| b.0).unwrap_or_default();
    blocking(move || assistant::compact(&kind, &id, &sid, req.provider.as_deref(), req.sources.as_deref()).map(Json).map_err(api)).await
}

async fn delete_session(Path((kind, id, sid)): Path<(String, String, String)>) -> ApiResult<Json<Value>> {
    blocking(move || {
        chats::delete(&kind, &id, &sid).map_err(api)?;
        Ok(Json(json!({ "ok": true })))
    })
    .await
}
