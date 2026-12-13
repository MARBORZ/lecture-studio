//! The Lecture Studio app: starts the embedded server on 127.0.0.1 and opens the window on it.
// No console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use ls_core::config;
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};

fn main() {
    tracing_subscriber::fmt().with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "info".into())).init();
    tauri::Builder::default()
        .setup(|app| {
            let ui = ui_dir(app.handle());
            let runtime = tokio::runtime::Runtime::new()?;
            // The fixed port keeps the window's origin (its localStorage); taken by another copy -> any free port.
            let bound = runtime.block_on(async {
                match ls_server::serve(SocketAddr::from((Ipv4Addr::LOCALHOST, config::DEFAULT_PORT)), ui.clone()).await {
                    Ok(bound) => Ok(bound),
                    Err(_) => ls_server::serve(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), ui).await,
                }
            })?;
            app.manage(runtime); // keeps the server's runtime alive for the app's lifetime
            tracing::info!("Lecture Studio on http://{bound}");
            let url = format!("http://{bound}/").parse()?;
            WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url))
                .title(config::APP_NAME)
                .inner_size(1440.0, 900.0)
                .min_inner_size(900.0, 600.0)
                .build()?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Lecture Studio")
        .run(|_app, event| {
            if let tauri::RunEvent::Exit = event {
                ls_core::whisper::unload(); // docs/BUGS.md B5: a loaded model makes Metal's teardown crash at exit
            }
        });
}

/// The built React UI: bundled with the app, or frontend/dist in development.
fn ui_dir(app: &tauri::AppHandle) -> PathBuf {
    if let Ok(dir) = app.path().resource_dir() {
        let bundled = dir.join("ui");
        if bundled.join("index.html").is_file() {
            return bundled;
        }
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../frontend/dist")
}
