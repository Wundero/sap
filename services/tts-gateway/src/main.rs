//! TTS gateway service entry point — text-to-speech streaming with tiered
//! model routing, standalone + conversation-attached delivery, and in-flight
//! cancellation.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use tts_gateway::cancel::CancellationRegistry;
use tts_gateway::config::TtsGatewayConfig;
use tts_gateway::routes::{self, AppState};
use tts_gateway::voices::VoiceCatalog;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer())
        .with(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let config = TtsGatewayConfig::load()?;

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(config.upstream_timeout_seconds))
        .build()
        .context("failed to build HTTP client")?;

    let voices = VoiceCatalog::load(&config.voices_path).unwrap_or_else(|e| {
        tracing::warn!(error = %e, path = %config.voices_path, "failed to load voice catalog; using placeholder");
        VoiceCatalog::placeholder()
    });

    let redis = match redis::Client::open(config.redis_url.as_str()) {
        Ok(client) => match client.get_connection_manager().await {
            Ok(conn) => Some(conn),
            Err(e) => {
                tracing::warn!(error = %e, "failed to connect to Redis; standalone delivery only");
                None
            }
        },
        Err(e) => {
            tracing::warn!(error = %e, "failed to open Redis client; standalone delivery only");
            None
        }
    };

    let state = Arc::new(AppState {
        config: config.clone(),
        http,
        voices: Arc::new(voices),
        cancels: Arc::new(CancellationRegistry::new()),
        redis,
    });

    let app = routes::create_router(state);

    let addr: SocketAddr = format!("0.0.0.0:{}", config.port)
        .parse()
        .context("invalid port")?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .context("failed to bind listener")?;

    tracing::info!(%addr, "tts-gateway listening");
    axum::serve(listener, app).await.context("server error")?;

    Ok(())
}
