use anyhow::Result;
use sap_queue::messages::PreprocessMessage;
use sap_queue::streams::Q_PREPROCESS;
use sap_redis::consumer::StreamConsumer;
use sap_redis::producer::StreamProducer;
use std::time::Duration;
use tracing::{error, info, warn};

const CONSUMER_GROUP: &str = "preprocess";
const DEFAULT_REDIS_URL: &str = "redis://127.0.0.1:6379/";
const DEFAULT_SHARED_VOLUME: &str = "/tmp/sap-audio";

#[tokio::main]
async fn main() -> Result<()> {
    let _guard = sap_otel::init("preprocess-worker")?;

    info!("preprocess-worker starting");

    // Load config (fall back to defaults if sap.toml is missing)
    let (redis_url, shared_volume) = load_or_default();
    info!(%redis_url, %shared_volume, "config loaded");

    // Health endpoint — liveness only, no external dependency.
    let health_port: u16 = std::env::var("HEALTH_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(9101);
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

    // Redis connections
    let client = redis::Client::open(redis_url.as_str())?;
    let mut conn = client
        .get_connection_manager()
        .await
        .expect("redis connection manager");
    let consumer_conn = client
        .get_connection_manager()
        .await
        .expect("redis consumer connection");

    let mut consumer = StreamConsumer::new(
        consumer_conn,
        Q_PREPROCESS,
        CONSUMER_GROUP,
        &consumer_name(),
    )
    .await
    .expect("create consumer");

    let mut producer = StreamProducer::new(conn.clone());

    claim_and_process_pending(&mut consumer, &mut producer, &mut conn, &shared_volume).await;

    info!("preprocess-worker listening on {Q_PREPROCESS}");

    // Main consumer loop
    loop {
        match consumer.next_message(5000).await {
            Ok(Some(reply)) => {
                for key in &reply.keys {
                    for entry in &key.ids {
                        let id = &entry.id;
                        let data: Option<String> = entry.get("data");

                        match data {
                            Some(raw) => {
                                match serde_json::from_str::<PreprocessMessage>(&raw) {
                                    Ok(mut msg) => {
                                        info!(
                                            job_id = %msg.job_id,
                                            audio = %msg.audio_path,
                                            "processing preprocess message"
                                        );
                                        record_queue_wait(&mut msg, id);
                                        match preprocess_worker::handler::process(
                                            msg,
                                            &shared_volume,
                                            &mut producer,
                                            &mut conn,
                                        )
                                        .await
                                        {
                                            Ok(()) => match consumer.ack_message(id).await {
                                                Ok(()) => {
                                                    info!(%id, "acked");
                                                }
                                                Err(e) => {
                                                    error!(%id, %e, "ack failed");
                                                }
                                            },
                                            Err(e) => {
                                                error!(%id, %e, "handler failed — not acking");
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        error!(%id, %e, "failed to deserialize message data");
                                        // Still ack — unparseable messages should not block
                                        let _ = consumer.ack_message(id).await;
                                    }
                                }
                            }
                            None => {
                                warn!(%id, "message has no data field");
                                let _ = consumer.ack_message(id).await;
                            }
                        }
                    }
                }
            }
            Ok(None) => {
                // No messages — idle loop, nothing to do
            }
            Err(e) => {
                error!(%e, "consumer read error");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

/// Try to load SapConfig, falling back to defaults if `sap.toml` is missing.
fn load_or_default() -> (String, String) {
    match sap_core::config::SapConfig::load() {
        Ok(cfg) => (cfg.redis_url, cfg.shared_volume_path),
        Err(e) => {
            warn!(%e, "failed to load sap.toml, using defaults");
            (
                DEFAULT_REDIS_URL.to_string(),
                DEFAULT_SHARED_VOLUME.to_string(),
            )
        }
    }
}

fn consumer_name() -> String {
    std::env::var("HOSTNAME").unwrap_or_else(|_| "preprocess-1".to_string())
}

/// Record the enqueue→dequeue wait for a message from its Redis stream entry id.
///
/// The entry id is `<unix_ms>-<seq>`; the millisecond prefix is the enqueue
/// timestamp. Only the main consume loop calls this — pending-claim (`XAUTOCLAIM`)
/// entries have ambiguous idle times and are deliberately not recorded.
fn record_queue_wait(msg: &mut PreprocessMessage, entry_id: &str) {
    let Some(id_ms) = entry_id
        .split('-')
        .next()
        .and_then(|s| s.parse::<u128>().ok())
    else {
        return;
    };
    let Ok(now_ms) = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
    else {
        return;
    };
    let wait =
        Duration::from_millis(u64::try_from(now_ms.saturating_sub(id_ms)).unwrap_or(u64::MAX));
    msg.usage.queue_wait = wait;
    sap_otel::usage_meter().record_queue_wait(&msg.job_id.to_string(), &msg.usage_context, wait);
}

/// Claim all pending messages from previous crashed instances.
async fn claim_and_process_pending(
    consumer: &mut StreamConsumer,
    producer: &mut StreamProducer,
    conn: &mut redis::aio::ConnectionManager,
    shared_volume: &str,
) {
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
            Some(raw) => match serde_json::from_str::<PreprocessMessage>(&raw) {
                Ok(msg) => {
                    match preprocess_worker::handler::process(msg, shared_volume, producer, conn)
                        .await
                    {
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
