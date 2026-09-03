use std::time::Duration;

use anyhow::{Context, Result};
use sap_core::config::SapConfig;
use sap_model::diarization::HttpDiarizationClient;
use sap_queue::messages::DiarizeMessage;
use sap_queue::streams::Q_DIARIZE;
use sap_redis::consumer::StreamConsumer;
use tracing::{error, info};

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "diarize_worker=info".into()),
        )
        .init();

    info!("diarize-worker starting");

    let config = SapConfig::load().context("failed to load SapConfig")?;

    // Health endpoint — liveness only, no external dependency.
    let health_port: u16 = std::env::var("HEALTH_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(9102);
    let health_app = axum::Router::new().route(
        "/health",
        axum::routing::get(|| async { axum::http::StatusCode::OK }),
    );
    let health_listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{health_port}"))
        .await
        .expect("bind health port");
    tokio::spawn(async move {
        axum::serve(health_listener, health_app).await.ok();
    });
    info!(%health_port, "health endpoint started");

    let diarize_client = HttpDiarizationClient::new(config.diarization_url);

    let client =
        redis::Client::open(config.redis_url.as_str()).context("failed to create Redis client")?;

    // Consumer connection (owns stream group operations)
    let consumer_conn = client
        .get_connection_manager()
        .await
        .context("failed to create consumer connection")?;

    // Handler connection (for job hash reads/writes + fan-in)
    let mut handler_conn = client
        .get_connection_manager()
        .await
        .context("failed to create handler connection")?;

    let mut consumer = StreamConsumer::new(consumer_conn, Q_DIARIZE, "diarize", "diarize-1")
        .await
        .context("failed to create stream consumer")?;

    // Claim pending messages on startup (messages idle for ≥ 30s)
    let claimed = consumer
        .claim_pending(Duration::from_secs(30))
        .await
        .context("failed to claim pending messages")?;
    if !claimed.ids.is_empty() {
        info!(count = claimed.ids.len(), "claimed pending messages");
    }

    // Main consume loop
    loop {
        match consumer.next_message(5000).await {
            Ok(Some(reply)) => {
                for stream_key in &reply.keys {
                    for entry in &stream_key.ids {
                        let msg_id = entry.id.clone();
                        let data: Option<String> = entry.get("data");
                        match data {
                            Some(raw) => match serde_json::from_str::<DiarizeMessage>(&raw) {
                                Ok(diarize_msg) => {
                                    let job_id = diarize_msg.job_id.to_string();
                                    info!(%job_id, msg_id = %msg_id, "processing diarize message");

                                    match diarize_worker::handler::process(
                                        diarize_msg,
                                        &diarize_client,
                                        &mut handler_conn,
                                    )
                                    .await
                                    {
                                        Ok(()) => {
                                            if let Err(e) = consumer.ack_message(&msg_id).await {
                                                error!(%job_id, error = %e, "failed to ack message");
                                            } else {
                                                info!(%job_id, "acked diarize message");
                                            }
                                        }
                                        Err(e) => {
                                            error!(%job_id, error = %e, "handler failed");
                                        }
                                    }
                                }
                                Err(e) => {
                                    error!(msg_id = %msg_id, error = %e, "failed to parse DiarizeMessage");
                                }
                            },
                            None => {
                                error!(msg_id = %msg_id, "message missing 'data' field");
                            }
                        }
                    }
                }
            }
            Ok(None) => {
                // No message within block window — continue polling
                continue;
            }
            Err(e) => {
                error!(error = %e, "stream read error, retrying in 1s");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}
