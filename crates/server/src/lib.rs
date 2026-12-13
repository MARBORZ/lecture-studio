//! The REST API the React app calls (`/api/...`) plus the built UI, on one local address.

pub mod error;
pub mod routes;

use std::net::SocketAddr;
use std::path::PathBuf;

use axum::{Json, Router, routing::get};
use ls_core::config;
use serde_json::{Value, json};
use tower_http::services::{ServeDir, ServeFile};

pub fn router(ui_dir: PathBuf) -> Router {
    let index = ui_dir.join("index.html");
    // Any path the API does not know is the single-page app (react-router decides).
    let ui = ServeDir::new(&ui_dir).fallback(ServeFile::new(index));
    Router::new()
        .route("/api/health", get(health))
        .merge(routes::settings::router())
        .merge(routes::projects::router())
        .merge(routes::lessons::router())
        .merge(routes::diary::router())
        .merge(routes::jobs::router())
        .merge(routes::system::router())
        .merge(routes::assistant::router())
        .merge(routes::videos::router())
        // an /api path no route knows is a JSON 404 (never the app's page, never a 405 from the file server)
        .nest_service("/api", axum::routing::any(api_not_found))
        .fallback_service(ui)
}

async fn api_not_found(method: axum::http::Method, axum::extract::OriginalUri(uri): axum::extract::OriginalUri) -> error::ApiError {
    error::ApiError::not_found(format!("Not found: {method} {}", uri.path()))
}

async fn health() -> Json<Value> {
    Json(json!({ "ok": true, "version": config::APP_VERSION }))
}

/// Bind and serve until the process ends. Returns the bound address once listening (port 0 = any free port).
pub async fn serve(addr: SocketAddr, ui_dir: PathBuf) -> anyhow::Result<SocketAddr> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let bound = listener.local_addr()?;
    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, router(ui_dir)).await {
            tracing::error!("server stopped: {e}");
        }
    });
    Ok(bound)
}
