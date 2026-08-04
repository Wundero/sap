//! Gateway service entry point — HTTP API for transcription job submission.

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::Context;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use gateway::config::GatewayConfig;
use gateway::routes;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer())
        .with(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let config = GatewayConfig::load()?;

    let redis_client =
        redis::Client::open(config.redis_url.as_str()).context("failed to open Redis client")?;
    let conn = redis_client
        .get_connection_manager()
        .await
        .context("failed to connect to Redis")?;

    let state = Arc::new(routes::AppState {
        conn,
        config: config.clone(),
    });

    let app = routes::create_router(state);

    let addr: SocketAddr = format!("0.0.0.0:{}", config.port)
        .parse()
        .context("invalid port")?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .context("failed to bind listener")?;

    tracing::info!(%addr, "gateway listening");
    axum::serve(listener, app).await.context("server error")?;

    Ok(())
}
