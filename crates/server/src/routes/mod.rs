pub mod assistant;
pub mod diary;
pub mod jobs;
pub mod lessons;
pub mod projects;
pub mod settings;
pub mod system;
pub mod videos;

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

/// Write a streamed request body to `dest`; a broken, empty or too large upload leaves nothing behind (`cleanup`).
pub async fn receive(body: Body, dest: &Path, max: u64, cleanup: &Path, too_big: Option<String>) -> Result<u64, crate::error::ApiError> {
    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;
    let fail = |e: String| async move {
        let _ = if cleanup.is_dir() { tokio::fs::remove_dir_all(cleanup).await } else { tokio::fs::remove_file(cleanup).await };
        Err(crate::error::ApiError::bad(e))
    };
    if let Some(d) = dest.parent() {
        tokio::fs::create_dir_all(d).await?;
    }
    let mut file = tokio::fs::File::create(dest).await?;
    let mut size: u64 = 0;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(c) => c,
            Err(e) => return fail(e.to_string()).await,
        };
        size += chunk.len() as u64;
        if size > max {
            drop(file);
            let _ = fail(String::new()).await;
            return Err(crate::error::ApiError::new(axum::http::StatusCode::PAYLOAD_TOO_LARGE, too_big.unwrap_or_else(|| ls_core::tr!("upload.too_big"))));
        }
        if let Err(e) = file.write_all(&chunk).await {
            return fail(e.to_string()).await;
        }
    }
    file.flush().await?;
    if size == 0 {
        drop(file);
        return fail(ls_core::tr!("file.empty")).await;
    }
    Ok(size)
}
