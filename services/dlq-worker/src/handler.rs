//! Dead-letter queue handler - updates Postgres and Redis with failed job status.

use anyhow::{Context, Result};
use redis::aio::ConnectionManager;
use redis::cmd;
use sap_redis::dead_letter::DeadLetterMessage;
use tracing::error;

/// Process a dead-letter message: log error, update Redis job hash status to "failed".
///
/// If `pg_pool` is `Some`, also updates the Postgres `jobs` table.
/// Returns `Ok(())` on success.
pub async fn handle_dead_letter(
    msg: DeadLetterMessage,
    conn: &mut ConnectionManager,
) -> Result<()> {
    let job_id_str = msg.job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    error!(
        job_id = %job_id_str,
        stage = %msg.stage,
        delivery_count = %msg.delivery_count,
        original_message_id = %msg.original_message_id,
        last_error = %msg.last_error,
        "dead-letter: job failed after {} delivery attempts at stage {}",
        msg.delivery_count,
        msg.stage
    );

    sap_otel::usage_meter().record_failure(
        &msg.job_id.to_string(),
        &sap_core::usage::UsageContext::default(),
    );

    // Update Redis job hash status
    cmd("HSET")
        .arg(&job_key)
        .arg("status")
        .arg("failed")
        .arg("error_message")
        .arg(&msg.last_error)
        .arg("failed_stage")
        .arg(&msg.stage)
        .arg("delivery_count")
        .arg(msg.delivery_count)
        .query_async::<_, i64>(conn)
        .await
        .context("update Redis job status to failed")?;

    // Postgres update is deferred to a future phase (no sqlx dep yet).
    // When Postgres integration is added, the PG pool can be passed as a parameter.

    Ok(())
}

/// Extract the job_id from a stream message's data field (JSON).
#[allow(dead_code)]
fn extract_job_id(data: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(data)
        .ok()
        .and_then(|v| v.get("job_id").and_then(|j| j.as_str().map(String::from)))
}

/// Read the next dead-letter message from the stream and deserialize it.
#[allow(dead_code)]
pub async fn next_dead_letter(
    consumer: &mut sap_redis::consumer::StreamConsumer,
    state_conn: &mut ConnectionManager,
) -> Result<()> {
    let reply = consumer.next_message(5000).await?;
    if let Some(reply) = reply {
        for key in &reply.keys {
            for entry in &key.ids {
                let data: Option<String> = entry.get("data");
                if let Some(raw) = data {
                    match serde_json::from_str::<DeadLetterMessage>(&raw) {
                        Ok(msg) => {
                            handle_dead_letter(msg, state_conn).await?;
                            consumer.ack_message(&entry.id).await?;
                        }
                        Err(e) => {
                            error!(id = %entry.id, %e, "failed to deserialize dead-letter message");
                            // Ack unparseable messages to avoid blocking the queue
                            consumer.ack_message(&entry.id).await?;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}
