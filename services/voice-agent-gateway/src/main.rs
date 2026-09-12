//! Voice Agent Gateway service entry point.

use std::net::SocketAddr;

use anyhow::Context;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use voice_agent_gateway::config::VoiceAgentConfig;
use voice_agent_gateway::{build_state, create_router};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer())
        .with(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let config = VoiceAgentConfig::load()?;
    let port = config.port;
    let redis_url = config.redis_url.clone();

    let redis_client =
        redis::Client::open(redis_url.as_str()).context("failed to open Redis client")?;

    let state = build_state(config, &redis_client).await?;

    let app = create_router(state);

    let addr: SocketAddr = format!("0.0.0.0:{port}").parse().context("invalid port")?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .context("failed to bind listener")?;

    tracing::info!(%addr, "voice-agent-gateway listening");
    axum::serve(listener, app).await.context("server error")?;

    Ok(())
}
