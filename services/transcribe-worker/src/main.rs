//! transcribe-worker — primary ASR transcription service that consumes
//! `q:transcribe-primary`, stores per-segment transcription results, and
//! participates in exactly-once fan-in with the diarize stage.

use anyhow::Result;
use sap_core::config::SapConfig;
use sap_model::asr_primary::VllmAsrClient;
use sap_queue::streams::Q_TRANSCRIBE_PRIMARY;
use sap_redis::consumer::StreamConsumer;
use std::time::Duration;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, fmt};

mod handler;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::registry()
        .with(fmt::layer())
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    tracing::info!("transcribe-worker starting");

    let config = SapConfig::load()?;

    // Health endpoint — liveness only, no external dependency.
    let health_port: u16 = std::env::var("HEALTH_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(9103);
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
    tracing::info!(%health_port, "health endpoint started");

    let redis_client = redis::Client::open(config.redis_url.as_str())?;
    let conn = redis_client.get_connection_manager().await?;
    let mut handler_conn = conn.clone();

    let client = VllmAsrClient::new(config.asr_primary_url.clone());

    let mut consumer =
        StreamConsumer::new(conn, Q_TRANSCRIBE_PRIMARY, "transcribe", "transcribe-1").await?;

    // Claim any pending messages that were left unacked
    if let Err(e) = consumer.claim_pending(Duration::from_secs(30)).await {
        tracing::warn!(%e, "claim_pending returned error (stream may be empty)");
    }

    loop {
        match consumer.next_message(5000).await {
            Ok(Some(reply)) => {
                for key in &reply.keys {
                    for entry in &key.ids {
                        let data: String = match entry.get("data") {
                            Some(d) => d,
                            None => {
                                tracing::warn!(id = %entry.id, "message missing data field");
                                continue;
                            }
                        };

                        let msg: sap_queue::messages::TranscribeMessage = match serde_json::from_str(
                            &data,
                        ) {
                            Ok(m) => m,
                            Err(e) => {
                                tracing::error!(%e, id = %entry.id, "failed to parse TranscribeMessage");
                                continue;
                            }
                        };

                        let job_id = msg.job_id.to_string();
                        tracing::info!(%job_id, "processing transcribe message");

                        match handler::process(
                            msg,
                            &client,
                            &mut handler_conn,
                            &config.shared_volume_path,
                        )
                        .await
                        {
                            Ok(()) => {
                                if let Err(e) = consumer.ack_message(&entry.id).await {
                                    tracing::error!(%e, id = %entry.id, "ack failed");
                                } else {
                                    tracing::info!(%job_id, "processed and acked");
                                }
                            }
                            Err(e) => {
                                tracing::error!(%e, %job_id, "process failed — message will be retried");
                            }
                        }
                    }
                }
            }
            Ok(None) => {
                // No message within block timeout — normal idle
            }
            Err(e) => {
                tracing::error!(%e, "consumer read error, sleeping 1s before retry");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}
