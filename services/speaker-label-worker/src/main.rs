use redis::aio::ConnectionManager;
use sap_queue::messages::SpeakerLabelMessage;
use sap_queue::streams::Q_SPEAKER_LABEL;
use sap_redis::consumer::StreamConsumer;
use speaker_label_worker::handler;
use std::time::Duration;
use tracing::{error, info, warn};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    let redis_url =
        std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".to_string());
    let client = redis::Client::open(redis_url.as_str())?;
    let conn: ConnectionManager = client.get_connection_manager().await?;

    let mut consumer = StreamConsumer::new(
        conn.clone(),
        Q_SPEAKER_LABEL,
        "speaker-label",
        "speaker-label-1",
    )
    .await?;

    claim_and_process_pending(&mut consumer, conn.clone()).await;

    info!(stream = Q_SPEAKER_LABEL, "speaker-label-worker consuming");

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
                        let msg: SpeakerLabelMessage = match serde_json::from_str(&data) {
                            Ok(msg) => msg,
                            Err(error) => {
                                warn!(id = %entry_id, %error, "dropping malformed message");
                                consumer.ack_message(&entry_id).await?;
                                continue;
                            }
                        };
                        match handler::handle(conn.clone(), &msg).await {
                            Ok(()) => {
                                consumer.ack_message(&entry_id).await?;
                                info!(job_id = %msg.job_id, "job forwarded to finalize queue");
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

/// Claim and process messages left pending by a previously crashed instance.
async fn claim_and_process_pending(consumer: &mut StreamConsumer, conn: ConnectionManager) {
    let reply = match consumer.claim_pending(Duration::from_secs(30)).await {
        Ok(reply) => reply,
        Err(error) => {
            warn!(%error, "claim_pending failed, continuing");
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

    for entry in &reply.ids {
        let entry_id = entry.id.clone();
        let Some(data) = entry.get::<String>("data") else {
            warn!(id = %entry_id, "claimed message missing data field");
            if let Err(error) = consumer.ack_message(&entry_id).await {
                error!(id = %entry_id, %error, "ack of claimed message failed");
            }
            continue;
        };
        let msg: SpeakerLabelMessage = match serde_json::from_str(&data) {
            Ok(msg) => msg,
            Err(error) => {
                error!(id = %entry_id, %error, "claimed message deserialization failed");
                if let Err(error) = consumer.ack_message(&entry_id).await {
                    error!(id = %entry_id, %error, "ack of claimed message failed");
                }
                continue;
            }
        };
        match handler::handle(conn.clone(), &msg).await {
            Ok(()) => {
                if let Err(error) = consumer.ack_message(&entry_id).await {
                    error!(id = %entry_id, %error, "ack of claimed message failed");
                }
                info!(job_id = %msg.job_id, "claimed job processed");
            }
            Err(error) => {
                error!(id = %entry_id, job_id = %msg.job_id, %error, "processing claimed message failed");
            }
        }
    }
}
