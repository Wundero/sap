//! Pub/sub bridge for synchronous transcript completion delivery.

use std::time::Duration;

use redis::RedisResult;
use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::TranscriptResult;

/// Publishes and awaits transcript results over Redis pub/sub.
///
/// A completion publisher writes a [`TranscriptResult`] to channel
/// `job:{job_id}:complete`; a waiter subscribes to that channel with a
/// bounded timeout.
pub struct CompletionBridge {
    conn: ConnectionManager,
    redis_url: String,
}

impl CompletionBridge {
    /// Create a bridge backed by the given connection manager and Redis URL.
    pub fn new(conn: ConnectionManager, redis_url: impl Into<String>) -> Self {
        Self {
            conn,
            redis_url: redis_url.into(),
        }
    }

    /// Publish a transcript result to the job's completion channel.
    pub async fn publish_completion(
        &mut self,
        job_id: &str,
        result: &TranscriptResult,
    ) -> RedisResult<()> {
        let channel = format!("job:{job_id}:complete");
        let payload = serde_json::to_string(result).expect("serialize TranscriptResult");
        cmd("PUBLISH")
            .arg(&channel)
            .arg(&payload)
            .query_async::<_, i64>(&mut self.conn)
            .await?;
        Ok(())
    }

    /// Subscribe to the job's completion channel and wait up to `timeout`.
    ///
    /// Returns `Ok(Some(result))` when a message arrives, `Ok(None)` on timeout.
    pub async fn wait_for_completion(
        &self,
        job_id: &str,
        timeout: Duration,
    ) -> RedisResult<Option<TranscriptResult>> {
        let channel = format!("job:{job_id}:complete");
        let client = redis::Client::open(self.redis_url.as_str())?;
        let mut pubsub_conn = client.get_async_pubsub().await?;
        pubsub_conn.subscribe(&channel).await?;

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
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use sap_core::types::{JobId, Segment, SpeakerCluster, TranscriptResult};

    async fn get_test_conn() -> ConnectionManager {
        let client = redis::Client::open("redis://127.0.0.1:6379/").unwrap();
        client.get_connection_manager().await.unwrap()
    }

    fn sample_result() -> TranscriptResult {
        TranscriptResult {
            job_id: JobId::new(),
            segments: vec![Segment {
                start: 0.0,
                end: 1.0,
                speaker: SpeakerCluster {
                    cluster_id: "spk_0".into(),
                    label: None,
                    confidence: None,
                },
                language: "en".into(),
                text: "hello".into(),
                confidence: 0.9,
                escalated: false,
                escalation_failed: false,
                snr: None,
                agreement_score: None,
                flagged_for_review: false,
                hypotheses: None,
                contested_spans: None,
                channel: None,
                keyterms: None,
            }],
            dominant_language: Some("en".into()),
            duration_seconds: 1.0,
            completed_at: Utc::now(),
        }
    }

    #[tokio::test]
    async fn publish_and_receive() {
        let job_id = uuid::Uuid::new_v4().to_string();
        let conn = get_test_conn().await;
        let bridge = CompletionBridge::new(conn, "redis://127.0.0.1:6379/");
        let result = sample_result();
        let expected_segments = result.segments.len();

        let jid = job_id.clone();
        let result_clone = result.clone();
        tokio::spawn(async move {
            let pub_conn = get_test_conn().await;
            let mut pub_bridge = CompletionBridge::new(pub_conn, "redis://127.0.0.1:6379/");
            tokio::time::sleep(Duration::from_millis(100)).await;
            pub_bridge
                .publish_completion(&jid, &result_clone)
                .await
                .expect("publish");
        });

        let received = bridge
            .wait_for_completion(&job_id, Duration::from_secs(5))
            .await
            .expect("wait");
        let received = received.expect("received a result");
        assert_eq!(received.segments.len(), expected_segments);
        assert_eq!(received.dominant_language, result.dominant_language);
    }

    #[tokio::test]
    async fn wait_timeout() {
        let job_id = uuid::Uuid::new_v4().to_string();
        let conn = get_test_conn().await;
        let bridge = CompletionBridge::new(conn, "redis://127.0.0.1:6379/");

        let received = bridge
            .wait_for_completion(&job_id, Duration::from_millis(100))
            .await
            .expect("wait");
        assert!(received.is_none(), "timeout returns None");
    }
}
