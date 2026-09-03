//! escalate-reconcile-worker: consume `q:escalate-reconcile` and forward to
//! `q:speaker-label`.
//!
//! Passthrough mode (`escalation_width == 0`) clears escalate-reconcile
//! fields on all segments before forwarding.

use anyhow::Context;
use escalate_reconcile_worker::handler;
use redis::aio::ConnectionManager;
use sap_core::config::SapConfig;
use sap_model::asr_secondary::HttpAsrSecondaryClient;
use sap_model::asr_tertiary::SherpaOnnxTertiaryClient;
use sap_queue::messages::EscalateReconcileMessage;
use sap_queue::streams::Q_ESCALATE_RECONCILE;
use sap_redis::consumer::StreamConsumer;
use std::time::Duration;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

/// Redis consumer-group name for this worker.
const GROUP: &str = "escalate-reconcile";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let config = SapConfig::load().context("load sap config")?;

    // Health endpoint — liveness only, no external dependency.
    let health_port: u16 = std::env::var("HEALTH_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(9105);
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

    let client = redis::Client::open(config.redis_url.as_str()).context("open redis client")?;
    let conn: ConnectionManager = client
        .get_connection_manager()
        .await
        .context("acquire redis connection")?;

    let asr_secondary = HttpAsrSecondaryClient::new(config.asr_secondary_url.clone());
    let asr_tertiary = SherpaOnnxTertiaryClient::new(config.asr_tertiary_url.clone());

    let mut consumer = StreamConsumer::new(conn.clone(), Q_ESCALATE_RECONCILE, GROUP, "worker-1")
        .await
        .context("create stream consumer")?;

    info!(
        stream = Q_ESCALATE_RECONCILE,
        group = GROUP,
        "escalate-reconcile-worker listening"
    );

    claim_and_process_pending(
        &mut consumer,
        &conn,
        &asr_secondary,
        &asr_tertiary,
        &config.shared_volume_path,
    )
    .await;

    loop {
        let Some(reply) = consumer.next_message(5000).await? else {
            continue;
        };
        for stream_key in &reply.keys {
            for entry in &stream_key.ids {
                let Some(data) = entry.get::<String>("data") else {
                    continue;
                };
                let msg: EscalateReconcileMessage =
                    serde_json::from_str(&data).context("parse escalate-reconcile message")?;

                match handler::process(
                    &conn,
                    &msg,
                    &asr_secondary,
                    &asr_tertiary,
                    &config.shared_volume_path,
                )
                .await
                {
                    Ok(()) => {
                        consumer.ack_message(&entry.id).await?;
                    }
                    Err(err) => {
                        tracing::error!(
                            job_id = %msg.job_id,
                            error = %err,
                            "handler failed; message left pending"
                        );
                    }
                }
            }
        }
    }
}

async fn claim_and_process_pending(
    consumer: &mut StreamConsumer,
    conn: &ConnectionManager,
    asr_secondary: &HttpAsrSecondaryClient,
    tertiary: &SherpaOnnxTertiaryClient,
    shared_volume: &str,
) {
    let reply = match consumer.claim_pending(Duration::from_secs(30)).await {
        Ok(reply) => reply,
        Err(err) => {
            error!(error = %err, "claim_pending failed, continuing");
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
        let data = match entry.get::<String>("data") {
            Some(data) => data,
            None => {
                warn!(id = %entry.id, "claimed message has no data field");
                let _ = consumer.ack_message(&entry.id).await;
                continue;
            }
        };

        let msg: EscalateReconcileMessage = match serde_json::from_str(&data) {
            Ok(msg) => msg,
            Err(err) => {
                error!(id = %entry.id, error = %err, "claimed message deserialization failed");
                let _ = consumer.ack_message(&entry.id).await;
                continue;
            }
        };

        match handler::process(conn, &msg, asr_secondary, tertiary, shared_volume).await {
            Ok(()) => {
                if let Err(err) = consumer.ack_message(&entry.id).await {
                    error!(id = %entry.id, error = %err, "ack of claimed message failed");
                }
            }
            Err(err) => {
                error!(
                    id = %entry.id,
                    job_id = %msg.job_id,
                    error = %err,
                    "processing claimed message failed; leaving pending"
                );
            }
        }
    }
}
