pub mod diary;
pub mod jobs;
pub mod lessons;
pub mod projects;
pub mod settings;
pub mod system;

use axum::body::Body;
use axum::http::{HeaderValue, Request, header};
use axum::response::{IntoResponse, Response};
use std::path::Path;
use tower::ServiceExt;
use tower_http::services::ServeFile;

/// A file with Range support (the player seeks), optionally as a download with a file name.
pub async fn send_file(path: &Path, mime: Option<&str>, download_name: Option<&str>, req: Request<Body>) -> Response {
    let mut svc = ServeFile::new(path);
    if let Some(m) = mime {
        svc = ServeFile::new_with_mime(path, &m.parse().unwrap_or(mime::APPLICATION_OCTET_STREAM));
    }
    let mut res = svc.oneshot(req).await.map(IntoResponse::into_response).unwrap_or_else(|e| match e {});
    if let Some(name) = download_name {
        let encoded: String = name.bytes().map(|b| if b.is_ascii_alphanumeric() || b".-_".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
        if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename*=UTF-8''{encoded}")) {
            res.headers_mut().insert(header::CONTENT_DISPOSITION, v);
        }
    }
    res
}
