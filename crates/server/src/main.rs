//! Standalone server (development, tests): the same API and UI as inside the app.

use std::net::{Ipv4Addr, SocketAddr};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "info".into())).init();
    let port: u16 = std::env::var("LS_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(ls_core::config::DEFAULT_PORT);
    let ui = std::env::var("LS_UI_DIR").map(Into::into).unwrap_or_else(|_| std::path::PathBuf::from("frontend/dist"));
    ls_core::startup(false);
    let bound = ls_server::serve(SocketAddr::from((Ipv4Addr::LOCALHOST, port)), ui).await?;
    tracing::info!("Lecture Studio API on http://{bound}");
    tokio::signal::ctrl_c().await?;
    Ok(())
}
