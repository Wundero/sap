//! Finalize worker entrypoint. Consumes `q:finalize`, assembles result,
//! publishes via pub/sub, and triggers webhook delivery.

use redis::aio::ConnectionManager;
use sap_queue::messages::FinalizeMessage;
use sap_queue::streams::Q_FINALIZE;
use sap_redis::consumer::StreamConsumer;
use std::time::Duration;
use tracing::{info, warn};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _guard = sap_otel::init("finalize-worker")?;

    // Usage-event persistence is optional: only constructed when a database
    // URL is configured. `connect` panics on a malformed URL, so we gate on the
    // env var's presence and let its absence degrade to a no-op recorder.
    let recorder: Option<sap_usage::UsageRecorder> = std::env::var("DATABASE_URL")
        .or_else(|_| std::env::var("SAP_POSTGRES_URL"))
        .ok()
        .map(|url| sap_usage::UsageRecorder::connect(&url));
    if recorder.is_none() {
        warn!("DATABASE_URL / SAP_POSTGRES_URL unset; usage events will not be persisted");
    }

    let redis_url =
        std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".to_string());

    // Health endpoint — liveness only, no external dependency.
    let health_port: u16 = std::env::var("HEALTH_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(9107);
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

    let client = redis::Client::open(redis_url.as_str())?;
    let conn: ConnectionManager = client.get_connection_manager().await?;

    let mut consumer =
        StreamConsumer::new(conn.clone(), Q_FINALIZE, "finalize", "finalize-1").await?;

    consumer.claim_pending(Duration::from_secs(30)).await?;

    info!(stream = Q_FINALIZE, "finalize-worker consuming");

    loop {
        match consumer.next_message(5000).await {
            Ok(Some(reply)) => {
                for stream_key in &reply.keys {
                    for entry in &stream_key.ids {
                        let entry_id = entry.id.clone();
                        let Some(data) = entry.get::<String>("data") else {
                            warn!(id = %entry_id, "message missing data field");
                            continue;
                        };
                        let msg: FinalizeMessage = match serde_json::from_str(&data) {
                            Ok(msg) => msg,
                            Err(error) => {
                                warn!(id = %entry_id, %error, "dropping malformed message");
                                consumer.ack_message(&entry_id).await?;
                                continue;
                            }
                        };
                        match finalize_worker::handler::handle(
                            conn.clone(),
                            &redis_url,
                            &msg,
                            recorder.as_ref(),
                        )
                        .await
                        {
                            Ok(()) => {
                                consumer.ack_message(&entry_id).await?;
                                info!(job_id = %msg.job_id, "job finalized");
                            }
                            Err(error) => {
                                warn!(
                                    job_id = %msg.job_id,
                                    %error,
                                    "handler failed; leaving message pending for retry"
                                );
                            }
                        }
                    }
                }
            }
            Ok(None) => {}
            Err(error) => warn!(%error, "stream read failed"),
        }
    }
}
