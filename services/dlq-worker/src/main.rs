use anyhow::Result;
use sap_queue::streams::Q_DEAD_LETTER;
use sap_redis::consumer::StreamConsumer;
use std::time::Duration;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

const CONSUMER_GROUP: &str = "dlq-monitor";
const DEFAULT_REDIS_URL: &str = "redis://127.0.0.1:6379/";
const DEFAULT_PORT: u16 = 8090;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    info!("dlq-worker starting");

    let redis_url = std::env::var("REDIS_URL").unwrap_or_else(|_| DEFAULT_REDIS_URL.to_string());
    let port: u16 = std::env::var("DLQ_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_PORT);

    let client = redis::Client::open(redis_url.as_str())?;
    let consumer_conn = client
        .get_connection_manager()
        .await
        .expect("redis consumer connection");
    let mut state_conn = client
        .get_connection_manager()
        .await
        .expect("redis state connection");

    let consumer_name = std::env::var("HOSTNAME").unwrap_or_else(|_| "dlq-worker-1".to_string());

    let mut consumer =
        StreamConsumer::new(consumer_conn, Q_DEAD_LETTER, CONSUMER_GROUP, &consumer_name)
            .await
            .expect("create dlq consumer");

    // Health endpoint
    let app = axum::Router::new().route(
        "/health",
        axum::routing::get(|| async { axum::http::StatusCode::OK }),
    );
    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}"))
        .await
        .expect("bind health port");
    tokio::spawn(async move {
        axum::serve(listener, app).await.ok();
    });
    info!(%port, "health endpoint started");

    // Claim any pending messages from previous crashed instance
    info!("claiming pending dead-letter messages from previous runs...");
    match consumer.claim_pending(Duration::from_secs(30)).await {
        Ok(reply) => {
            for entry in &reply.ids {
                let data: Option<String> = entry.get("data");
                if let Some(raw) = data {
                    match serde_json::from_str::<sap_redis::dead_letter::DeadLetterMessage>(&raw) {
                        Ok(msg) => {
                            if let Err(e) =
                                dlq_worker::handler::handle_dead_letter(msg, &mut state_conn).await
                            {
                                error!(id = %entry.id, %e, "failed to process claimed dead-letter message");
                            }
                        }
                        Err(e) => {
                            error!(id = %entry.id, %e, "failed to deserialize claimed dead-letter message");
                        }
                    }
                    let _ = consumer.ack_message(&entry.id).await;
                }
            }
        }
        Err(e) => {
            error!(%e, "claim_pending failed on dead-letter stream");
        }
    }

    info!("dlq-worker listening on {Q_DEAD_LETTER}");

    // Main consumer loop
    loop {
        match consumer.next_message(5000).await {
            Ok(Some(reply)) => {
                for key in &reply.keys {
                    for entry in &key.ids {
                        let data: Option<String> = entry.get("data");
                        match data {
                            Some(raw) => {
                                match serde_json::from_str::<
                                    sap_redis::dead_letter::DeadLetterMessage,
                                >(&raw)
                                {
                                    Ok(msg) => {
                                        info!(job_id = %msg.job_id, "processing dead-letter message");
                                        match dlq_worker::handler::handle_dead_letter(
                                            msg,
                                            &mut state_conn,
                                        )
                                        .await
                                        {
                                            Ok(()) => {
                                                if let Err(e) =
                                                    consumer.ack_message(&entry.id).await
                                                {
                                                    error!(id = %entry.id, %e, "ack failed");
                                                }
                                            }
                                            Err(e) => {
                                                error!(id = %entry.id, %e, "handler failed — not acking");
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        error!(id = %entry.id, %e, "failed to deserialize dead-letter message");
                                        let _ = consumer.ack_message(&entry.id).await;
                                    }
                                }
                            }
                            None => {
                                tracing::warn!(id = %entry.id, "dead-letter message has no data field");
                                let _ = consumer.ack_message(&entry.id).await;
                            }
                        }
                    }
                }
            }
            Ok(None) => { /* idle */ }
            Err(e) => {
                error!(%e, "dlq consumer read error");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}
