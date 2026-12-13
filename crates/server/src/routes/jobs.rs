//! /api/jobs: the job list and its live stream. Phase 1: no jobs run yet (the pipeline is phase 2), but the stream
//! already carries the library signal, so changes made through MCP reach the open window.

use std::convert::Infallible;
use std::time::Duration;

use axum::Router;
use axum::extract::{Json, Query};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::get;
use futures::Stream;
use ls_core::fs::read_json;
use ls_core::settings::store;
use ls_core::storage::LibraryDb;
use serde::Deserialize;
use serde_json::{Value, json};

pub fn router() -> Router {
    Router::new()
        .route("/api/jobs", get(list))
        .route("/api/jobs/history", get(history).delete(clear_history))
        .route("/api/jobs/stream", get(stream))
}

async fn list() -> Json<Value> {
    Json(json!([]))
}

#[derive(Deserialize)]
struct Page {
    #[serde(default = "one")]
    page: usize,
    #[serde(default = "twenty")]
    size: usize,
}
fn one() -> usize {
    1
}
fn twenty() -> usize {
    20
}

/// Finished jobs, newest first: the history file the Python app wrote too.
async fn history(Query(p): Query<Page>) -> Json<Value> {
    let items: Vec<Value> = read_json(&store::paths().job_history()).unwrap_or_default();
    let total = items.len();
    let (page, size) = (p.page.max(1), p.size.clamp(1, 100));
    let slice: Vec<Value> = items.into_iter().rev().skip((page - 1) * size).take(size).collect();
    Json(json!({ "items": slice, "total": total, "page": page, "size": size }))
}

async fn clear_history() -> Json<Value> {
    let _ = ls_core::fs::write_json(&store::paths().job_history(), &json!([]));
    Json(json!({ "ok": true }))
}

/// Server-sent events: the job list when it changes ("data"), and "library" when another process changed the library.
async fn stream() -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let events = async_stream::stream! {
        let mut last = String::new();
        let mut signal = LibraryDb::change_signal();
        loop {
            let payload = "[]".to_string();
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
