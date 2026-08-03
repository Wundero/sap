use align_merge_worker::handler;
use redis::aio::ConnectionManager;
use sap_queue::messages::AlignMergeMessage;
use sap_queue::streams::Q_ALIGN_MERGE;
use sap_redis::consumer::StreamConsumer;
use std::env;
use tracing::{error, info};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    let redis_url = env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/".into());
    info!(%redis_url, "align-merge-worker starting");

    let client = redis::Client::open(redis_url.as_str())?;
    let conn: ConnectionManager = client.get_connection_manager().await?;

    let mut consumer = StreamConsumer::new(conn.clone(), Q_ALIGN_MERGE, "align-merge", "worker-1")
        .await?;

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
