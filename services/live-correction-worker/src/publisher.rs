//! Correction publish bridge for the live-correction worker.
//!
//! Publishes [`CorrectionMessage`]s to Redis channel `session:{id}:corrections`
//! for relay to the client WebSocket by the live gateway.

use redis::aio::ConnectionManager;
use sap_live_core::events::CorrectionSpan;
use sap_live_core::messages::CorrectionMessage;

/// Name of the Redis channel carrying corrections for `session_id`.
fn corrections_channel(session_id: &str) -> String {
    format!("session:{session_id}:corrections")
}

/// Publish correction spans for `session_id` to the corrections channel.
///
/// Serializes a [`CorrectionMessage`] to JSON and `PUBLISH`es it to
/// `session:{session_id}:corrections`.
///
/// This is the fire-and-forget boundary: Redis/serialization errors are
/// propagated to the caller, which decides whether to log and continue.
/// Errors are never swallowed here.
pub async fn publish_correction(
    conn: &mut ConnectionManager,
    session_id: &str,
    stream_id: &str,
    channel: u8,
    window: &sap_live_core::events::CorrectionWindow,
    spans: &[CorrectionSpan],
) -> anyhow::Result<()> {
    let message = CorrectionMessage {
        session_id: session_id.to_string(),
        stream_id: stream_id.to_string(),
        channel,
        window: window.clone(),
        spans: spans.to_vec(),
    };
    let payload = serde_json::to_string(&message)?;
    redis::cmd("PUBLISH")
        .arg(corrections_channel(session_id))
        .arg(&payload)
        .query_async::<_, i64>(conn)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    const REDIS_URL: &str = "redis://127.0.0.1:6379/";

    /// Fresh session id unique per process + call; avoids channel collisions.
    fn fresh_session_id() -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before UNIX epoch")
            .as_nanos();
        format!("test-{}-{nanos}", std::process::id())
    }

    fn sample_span(n: usize) -> CorrectionSpan {
        CorrectionSpan {
            start_char: n,
            end_char: n + 4,
            old_text: format!("old{n}"),
            new_text: format!("new{n}"),
        }
    }

    /// Subscribe to the corrections channel for `session_id` before any
    /// publish, so no message can be missed.
    async fn subscribe(client: &redis::Client, session_id: &str) -> redis::aio::PubSub {
        let mut pubsub = client.get_async_pubsub().await.expect("pubsub connection");
        pubsub
            .subscribe(corrections_channel(session_id))
            .await
            .expect("subscribe");
        pubsub
    }

    /// Await the next message on `pubsub` and deserialize it.
    async fn next_correction(pubsub: &mut redis::aio::PubSub) -> CorrectionMessage {
        let msg = tokio::time::timeout(Duration::from_secs(5), pubsub.on_message().next())
            .await
            .expect("timed out waiting for correction message")
            .expect("pubsub stream ended");
        let payload = msg.get_payload::<String>().expect("payload as string");
        serde_json::from_str(&payload).expect("deserialize CorrectionMessage")
    }

    #[tokio::test]
    async fn test_publish_success() {
        let session_id = fresh_session_id();
        let client = redis::Client::open(REDIS_URL).expect("redis client");
        let mut conn = client
            .get_connection_manager()
            .await
            .expect("connection manager");
        let mut pubsub = subscribe(&client, &session_id).await;

        let window = sap_live_core::events::CorrectionWindow {
            start_ts: 1.0,
            end_ts: 2.5,
        };
        let span = sample_span(0);

        publish_correction(
            &mut conn,
            &session_id,
            "0",
            1,
            &window,
            std::slice::from_ref(&span),
        )
        .await
        .expect("publish");

        let received = next_correction(&mut pubsub).await;
        assert_eq!(received.session_id, session_id);
        assert_eq!(received.stream_id, "0");
        assert_eq!(received.channel, 1);
        assert_eq!(received.window, window);
        assert_eq!(received.spans, vec![span]);
    }

    #[tokio::test]
    async fn test_publish_multiple_spans() {
        let session_id = fresh_session_id();
        let client = redis::Client::open(REDIS_URL).expect("redis client");
        let mut conn = client
            .get_connection_manager()
            .await
            .expect("connection manager");
        let mut pubsub = subscribe(&client, &session_id).await;

        let window = sap_live_core::events::CorrectionWindow {
            start_ts: 10.0,
            end_ts: 20.0,
        };
        let spans = vec![sample_span(0), sample_span(1), sample_span(2)];

        publish_correction(&mut conn, &session_id, "0", 1, &window, &spans)
            .await
            .expect("publish");

        let received = next_correction(&mut pubsub).await;
        assert_eq!(received.session_id, session_id);
        assert_eq!(received.window, window);
        assert_eq!(received.spans, spans, "all spans present, in order");
    }

    /// Empty-span publish must still succeed and deliver a message with an
    /// empty `spans` vec: the early-return on no spans lives in the caller's
    /// main loop, not in this publisher.
    #[tokio::test]
    async fn test_publish_empty_spans() {
        let session_id = fresh_session_id();
        let client = redis::Client::open(REDIS_URL).expect("redis client");
        let mut conn = client
            .get_connection_manager()
            .await
            .expect("connection manager");
        let mut pubsub = subscribe(&client, &session_id).await;

        let window = sap_live_core::events::CorrectionWindow {
            start_ts: 0.0,
            end_ts: 1.0,
        };
        let spans: &[CorrectionSpan] = &[];

        publish_correction(&mut conn, &session_id, "0", 1, &window, spans)
            .await
            .expect("publish");

        let received = next_correction(&mut pubsub).await;
        assert_eq!(received.session_id, session_id);
        assert_eq!(received.window, window);
        assert!(received.spans.is_empty(), "spans delivered as empty vec");
    }
}
