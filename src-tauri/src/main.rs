//! The Lecture Studio app: starts the embedded server on 127.0.0.1 and opens the window on it.
//! `--mcp`: no window, the MCP server on stdin/stdout (what "Connect Claude" registers in Claude's config).
// No console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Mutex;

use ls_core::config;
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};

fn main() {
    if std::env::args().any(|a| a == "--mcp") {
        // stdout is the protocol: logs go to the file only
        init_logs("mcp.log", false);
        ls_core::mcp::run_stdio();
        return;
    }
    init_logs("app.log", true);
    tracing::info!("Lecture Studio {} starting", config::APP_VERSION);
    ls_core::startup(!cfg!(debug_assertions));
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
            // the sidebar's Stop button and the uninstaller end the app, not just the server
            let handle = app.handle().clone();
            ls_server::routes::system::set_on_quit(Box::new(move || handle.exit(0)));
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

/// Logs into <settings home>/logs/<name> (and the terminal when there is one).
fn init_logs(name: &str, console: bool) {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    let filter = tracing_subscriber::EnvFilter::new(std::env::var("RUST_LOG").unwrap_or_else(|_| "info".into()));
    let dir = config::logs_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(name);
    // keep the log small: start over past 5 MB
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 5 * 1024 * 1024) {
        let _ = std::fs::rename(&path, path.with_extension("log.1"));
    }
    let file = std::fs::OpenOptions::new().create(true).append(true).open(&path).ok();
    let file_layer = file.map(|f| tracing_subscriber::fmt::layer().with_ansi(false).with_writer(Mutex::new(f)));
    let console_layer = console.then(|| tracing_subscriber::fmt::layer().with_writer(std::io::stderr));
    let _ = tracing_subscriber::registry().with(filter).with(file_layer).with(console_layer).try_init();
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
