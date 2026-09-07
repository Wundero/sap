//! Fallback ingest service entry point — HTTP chunk ingestion with Bearer auth.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use sap_auth::config::AuthConfig;

use fallback_ingest::{AppState, create_router};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let port = std::env::var("PORT")
        .unwrap_or_else(|_| "3200".to_string())
        .parse::<u16>()
        .map_err(|e| anyhow::anyhow!("invalid PORT: {e}"))?;

    let audio_root =
        PathBuf::from(std::env::var("AUDIO_ROOT").unwrap_or_else(|_| "/data/audio".to_string()));
    let auth_config = Arc::new(AuthConfig::from_env());
    let state = Arc::new(AppState::new(auth_config, audio_root));
    let app = create_router(state);

    let addr: SocketAddr = format!("0.0.0.0:{port}")
        .parse()
        .map_err(|e| anyhow::anyhow!("invalid bind address: {e}"))?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, "fallback-ingest listening");
    axum::serve(listener, app).await?;
    Ok(())
}
