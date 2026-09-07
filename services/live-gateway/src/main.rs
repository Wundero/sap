//! Live Gateway service entry point — HTTP session lifecycle + WebSocket ingestion.

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Context;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use live_gateway::config::LiveGatewayConfig;
use live_gateway::reaper::SessionReaper;
use live_gateway::{build_state, create_router};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer())
        .with(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let config = LiveGatewayConfig::load()?;
    let port = config.port;
    let redis_url = config.redis_url.clone();

    let redis_client =
        redis::Client::open(redis_url.as_str()).context("failed to open Redis client")?;

    let reaper_conn = redis_client
        .get_connection_manager()
        .await
        .context("failed to connect reaper to Redis")?;
    let reaper = SessionReaper::new(
        reaper_conn,
        PathBuf::from(config.shared_volume_root.clone()),
        config.live.reaper.unclaimed_session_ttl_seconds,
        config.live.reaper.reaper_interval_seconds,
    );
    tokio::spawn(async move { reaper.run().await });

    let state = build_state(config, &redis_client).await?;

    let relay = live_gateway::correction_relay::CorrectionRelay::new(
        redis_client.clone(),
        state.connections.clone(),
    );
    tokio::spawn(async move {
        if let Err(error) = relay.run().await {
            tracing::error!(%error, "correction relay exited with error");
        }
    });

    let app = create_router(state);

    let addr: SocketAddr = format!("0.0.0.0:{port}").parse().context("invalid port")?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .context("failed to bind listener")?;

    tracing::info!(%addr, "live-gateway listening");
    axum::serve(listener, app).await.context("server error")?;

    Ok(())
}
