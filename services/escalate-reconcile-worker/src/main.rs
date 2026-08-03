//! escalate-reconcile-worker: consume `q:escalate-reconcile` and forward to
//! `q:speaker-label`.
//!
//! Passthrough mode (`escalation_width == 0`) clears escalate-reconcile
//! fields on all segments before forwarding.

use anyhow::Context;
use escalate_reconcile_worker::handler;
use redis::aio::ConnectionManager;
use sap_core::config::SapConfig;
use sap_queue::messages::EscalateReconcileMessage;
use sap_queue::streams::Q_ESCALATE_RECONCILE;
use sap_redis::consumer::StreamConsumer;
use tracing::info;
use tracing_subscriber::EnvFilter;

/// Redis consumer-group name for this worker.
const GROUP: &str = "escalate-reconcile";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let config = SapConfig::load().context("load sap config")?;
    let client = redis::Client::open(config.redis_url.as_str())
        .context("open redis client")?;
    let conn: ConnectionManager = client
        .get_connection_manager()
        .await
        .context("acquire redis connection")?;

    let mut consumer = StreamConsumer::new(
        conn.clone(),
        Q_ESCALATE_RECONCILE,
        GROUP,
        "worker-1",
    )
    .await
    .context("create stream consumer")?;

    info!(
        stream = Q_ESCALATE_RECONCILE,
        group = GROUP,
        "escalate-reconcile-worker listening"
    );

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

                match handler::process(&conn, &msg).await {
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
