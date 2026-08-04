//! Held-connection management via Redis pub/sub completion bridge.

use std::time::Duration;

use redis::aio::ConnectionManager;
use sap_core::types::TranscriptResult;
use sap_redis::pubsub::CompletionBridge;

/// Wait for a transcription job to complete via Redis pub/sub.
pub async fn wait_for_job(
    conn: ConnectionManager,
    redis_url: &str,
    job_id: &str,
    timeout: Duration,
) -> anyhow::Result<Option<TranscriptResult>> {
    let bridge = CompletionBridge::new(conn, redis_url);
    let result = bridge.wait_for_completion(job_id, timeout).await?;
    Ok(result)
}

/// Subscribe to the completion channel, run `enqueue_fn`, then wait for the result.
///
/// Subscribes before enqueuing to avoid a race where the downstream worker
/// publishes before the HTTP gateway has subscribed.
pub async fn subscribe_then_wait(
    redis_url: &str,
    job_id: &str,
    enqueue_fn: impl std::future::Future<Output = anyhow::Result<()>>,
    timeout: Duration,
) -> anyhow::Result<Option<TranscriptResult>> {
    let client = redis::Client::open(redis_url)?;
    let mut pubsub_conn = client.get_async_pubsub().await?;
    let channel = format!("job:{job_id}:complete");
    pubsub_conn.subscribe(&channel).await?;

    // Enqueue after subscribing — ensures pub/sub listener is ready
    enqueue_fn.await?;

    let result = tokio::time::timeout(timeout, async {
        use futures_util::StreamExt;
        while let Some(msg) = pubsub_conn.on_message().next().await {
            let payload: String = msg.get_payload().unwrap_or_default();
            if let Ok(result) = serde_json::from_str::<TranscriptResult>(&payload) {
                return Ok(Some(result));
            }
        }
        Ok(None)
    })
    .await;

    match result {
        Ok(inner) => inner,
        Err(_) => Ok(None),
    }
}
