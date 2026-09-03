use align_merge_worker::handler;
use redis::aio::ConnectionManager;
use sap_queue::messages::AlignMergeMessage;
use sap_queue::streams::Q_ALIGN_MERGE;
use sap_redis::consumer::StreamConsumer;
use std::env;
use std::time::Duration;
use tracing::{error, info, warn};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    let redis_url = env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/".into());
    info!(%redis_url, "align-merge-worker starting");

    // Health endpoint — liveness only, no external dependency.
    let health_port: u16 = std::env::var("HEALTH_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(9104);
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
    let mut conn: ConnectionManager = client.get_connection_manager().await?;

    let mut consumer =
        StreamConsumer::new(conn.clone(), Q_ALIGN_MERGE, "align-merge", "worker-1").await?;

    claim_and_process_pending(&mut consumer, &mut conn).await;

    info!("align-merge-worker ready, listening on {}", Q_ALIGN_MERGE);

    loop {
        match consumer.next_message(5000).await {
            Ok(Some(reply)) => {
                for stream_key in &reply.keys {
                    for entry in &stream_key.ids {
                        let data: String = match entry.get("data") {
                            Some(d) => d,
                            None => {
                                error!(id = %entry.id, "missing data field in stream entry");
                                consumer.ack_message(&entry.id).await?;
                                continue;
                            }
                        };

                        let msg: AlignMergeMessage = match serde_json::from_str(&data) {
                            Ok(m) => m,
                            Err(e) => {
                                error!(id = %entry.id, error = %e, "failed to parse AlignMergeMessage");
                                consumer.ack_message(&entry.id).await?;
                                continue;
                            }
                        };

                        let job_id = msg.job_id.to_string();
                        info!(job_id = %job_id, "received align-merge message");

                        let mut handler_conn = conn.clone();
                        match handler::handle_merge(&mut handler_conn, &job_id).await {
                            Ok(()) => {
                                info!(job_id = %job_id, "merge complete");
                                consumer.ack_message(&entry.id).await?;
                            }
                            Err(e) => {
                                error!(job_id = %job_id, error = %e, "merge failed");
                                // ACK anyway to avoid poison-pill loop; dead-letter would go here
                                consumer.ack_message(&entry.id).await?;
                            }
                        }
                    }
                }
            }
            Ok(None) => {
                // No message within block window; loop continues
            }
            Err(e) => {
                error!(error = %e, "error reading from stream");
                tokio::time::sleep(tokio::time::Duration::from_secs(1)).await;
            }
        }
    }
}

/// Claim all pending messages from previous crashed instances.
async fn claim_and_process_pending(consumer: &mut StreamConsumer, conn: &mut ConnectionManager) {
    let reply = match consumer.claim_pending(Duration::from_secs(30)).await {
        Ok(r) => r,
        Err(e) => {
            warn!(%e, "claim_pending failed, continuing");
            return;
        }
    };

    if reply.ids.is_empty() {
        return;
    }

    info!(
        count = reply.ids.len(),
        "claimed pending messages, processing"
    );

    // Process claimed entries. The keys/ids structure mirrors StreamReadReply.
    for entry in &reply.ids {
        let data: Option<String> = entry.get("data");
        match data {
            Some(raw) => match serde_json::from_str::<AlignMergeMessage>(&raw) {
                Ok(msg) => {
                    let job_id = msg.job_id.to_string();
                    match handler::handle_merge(conn, &job_id).await {
                        Ok(()) => {
                            if let Err(e) = consumer.ack_message(&entry.id).await {
                                error!(id = %entry.id, %e, "ack of claimed message failed");
                            }
                        }
                        Err(e) => {
                            error!(id = %entry.id, %e, "processing claimed message failed");
                        }
                    }
                }
                Err(e) => {
                    error!(id = %entry.id, %e, "claimed message deserialization failed");
                    let _ = consumer.ack_message(&entry.id).await;
                }
            },
            None => {
                warn!(id = %entry.id, "claimed message has no data field");
                let _ = consumer.ack_message(&entry.id).await;
            }
        }
    }
}
