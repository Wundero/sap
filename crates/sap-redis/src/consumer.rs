//! Redis stream consumer group reader with ack and pending-claim support.

use std::time::Duration;

use redis::aio::ConnectionManager;
use redis::streams::{StreamClaimReply, StreamReadReply};
use redis::{AsyncCommands, RedisResult, cmd};
use tracing::{debug, error, warn};

/// A consumer group reader for a Redis stream.
///
/// Owns a [`ConnectionManager`] and the consumer-group identity
/// (stream key, group name, consumer name). The group is created
/// idempotently on construction: a `BUSYGROUP` error is ignored.
pub struct StreamConsumer {
    conn: ConnectionManager,
    stream_key: String,
    group: String,
    consumer_name: String,
}

/// Configuration for the background XAUTOCLAIM reaper task.
#[derive(Debug, Clone)]
pub struct ReaperConfig {
    /// Minimum idle time in milliseconds before a message is considered stale.
    pub min_idle_ms: u64,
    /// Interval in seconds between reaper cycles.
    pub claim_interval_secs: u64,
    /// Maximum number of delivery attempts before routing to dead-letter.
    pub max_delivery_count: u32,
    /// Redis stream key for the dead-letter queue.
    pub dead_letter_stream: String,
}

impl Default for ReaperConfig {
    fn default() -> Self {
        Self {
            min_idle_ms: 60_000,
            claim_interval_secs: 30,
            max_delivery_count: 3,
            dead_letter_stream: "q:dead-letter".to_string(),
        }
    }
}

fn extract_job_id(data: &str) -> String {
    serde_json::from_str::<serde_json::Value>(data)
        .ok()
        .and_then(|v| v.get("job_id").and_then(|j| j.as_str().map(String::from)))
        .unwrap_or_default()
}

impl StreamConsumer {
    /// Create a new consumer and its consumer group.
    ///
    /// Runs `XGROUP CREATE ... MKSTREAM` so the stream is created if absent.
    /// If the group already exists (`BUSYGROUP`), the error is ignored so
    /// the call is idempotent.
    pub async fn new(
        conn: ConnectionManager,
        stream_key: &str,
        group: &str,
        consumer_name: &str,
    ) -> RedisResult<Self> {
        let consumer = Self {
            conn,
            stream_key: stream_key.to_string(),
            group: group.to_string(),
            consumer_name: consumer_name.to_string(),
        };
        consumer.create_group().await?;
        Ok(consumer)
    }

    async fn create_group(&self) -> RedisResult<()> {
        let result: RedisResult<()> = self
            .conn
            .clone()
            .xgroup_create_mkstream(&self.stream_key, &self.group, "0")
            .await;
        match result {
            Ok(()) => Ok(()),
            Err(e) => {
                if e.to_string().contains("BUSYGROUP") {
                    debug!(group = %self.group, "consumer group already exists");
                    Ok(())
                } else {
                    Err(e)
                }
            }
        }
    }

    /// Read new (undelivered) messages for this consumer group.
    ///
    /// Uses `>` as the read id. Blocks up to `block_ms` for new messages.
    /// Returns `Ok(None)` when no message arrives within the block window.
    pub async fn next_message(&mut self, block_ms: u64) -> RedisResult<Option<StreamReadReply>> {
        let opts = redis::streams::StreamReadOptions::default()
            .group(&self.group, &self.consumer_name)
            .block(usize::try_from(block_ms).unwrap_or(usize::MAX));

        let reply: StreamReadReply = self
            .conn
            .xread_options(&[self.stream_key.as_str()], &[">"], &opts)
            .await?;
        if reply.keys.is_empty() {
            Ok(None)
        } else {
            Ok(Some(reply))
        }
    }

    /// Acknowledge a message by its stream id (`XACK`).
    pub async fn ack_message(&mut self, id: &str) -> RedisResult<()> {
        let count: usize = self.conn.xack(&self.stream_key, &self.group, &[id]).await?;
        debug!(id, acked = count, "ack");
        Ok(())
    }

    /// Autoclaim pending messages idle for at least `min_idle`.
    ///
    /// Wraps `XAUTOCLAIM`. Returns the claimed entries.
    pub async fn claim_pending(&mut self, min_idle: Duration) -> RedisResult<StreamClaimReply> {
        use redis::{FromRedisValue, Value};
        let min_idle_ms: usize = min_idle.as_millis().try_into().unwrap_or(usize::MAX);
        let reply: Value = cmd("XAUTOCLAIM")
            .arg(&self.stream_key)
            .arg(&self.group)
            .arg(&self.consumer_name)
            .arg(min_idle_ms)
            .arg("0")
            .query_async(&mut self.conn)
            .await?;

        // XAUTOCLAIM returns [cursor: BulkString, entries: Array].
        // Extract the entries array (index 1) and deserialize as StreamClaimReply.
        let entries = match &reply {
            Value::Bulk(parts) if parts.len() >= 2 => parts[1].clone(),
            _ => Value::Bulk(vec![]),
        };
        StreamClaimReply::from_redis_value(&entries)
    }

    /// Number of pending (delivered-but-unacked) entries for this group.
    pub async fn pending_count(&mut self) -> RedisResult<usize> {
        let reply: redis::streams::StreamPendingReply =
            self.conn.xpending(&self.stream_key, &self.group).await?;
        Ok(reply.count())
    }

    /// Run a single reaper cycle: XAUTOCLAIM stale messages and process them.
    ///
    /// For each claimed message, checks the `delivery_count` in the job state hash
    /// (via `state_conn`). Messages exceeding `max_delivery_count` are ACK'd and
    /// routed to the dead-letter stream. Messages below the threshold have their
    /// `delivery_count` incremented.
    pub async fn reclaim_stale(
        &mut self,
        config: &ReaperConfig,
        state_conn: &mut ConnectionManager,
    ) -> RedisResult<()> {
        let claim_reply = self
            .claim_pending(Duration::from_millis(config.min_idle_ms))
            .await?;

        for entry in &claim_reply.ids {
            let data: String = entry.get("data").unwrap_or_default();
            let job_id = extract_job_id(&data);
            if job_id.is_empty() {
                continue;
            }

            let job_key = format!("job:{job_id}");
            let count_raw: Option<String> = cmd("HGET")
                .arg(&job_key)
                .arg("delivery_count")
                .query_async(&mut *state_conn)
                .await?;
            let delivery_count: u32 = count_raw
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);

            if delivery_count >= config.max_delivery_count {
                self.ack_message(&entry.id).await?;

                let stage = self.group.clone();
                let dl_msg = crate::dead_letter::DeadLetterMessage {
                    job_id: sap_core::types::JobId(
                        uuid::Uuid::parse_str(&job_id).unwrap_or_default(),
                    ),
                    stage,
                    original_message_id: entry.id.clone(),
                    delivery_count,
                    last_error: format!(
                        "exceeded max delivery count ({})",
                        config.max_delivery_count
                    ),
                    moved_at: chrono::Utc::now(),
                };
                let dl_json = serde_json::to_string(&dl_msg).unwrap_or_default();

                let _: () = cmd("XADD")
                    .arg(&config.dead_letter_stream)
                    .arg("*")
                    .arg("data")
                    .arg(&dl_json)
                    .query_async(&mut *state_conn)
                    .await?;

                let _: () = cmd("HSET")
                    .arg(&job_key)
                    .arg("status")
                    .arg("failed")
                    .arg("error_message")
                    .arg(&dl_msg.last_error)
                    .query_async(&mut *state_conn)
                    .await?;

                error!(
                    job_id = %job_id,
                    stage = %dl_msg.stage,
                    delivery_count = %delivery_count,
                    original_message_id = %entry.id,
                    "message exceeded max delivery count, moved to dead-letter"
                );
            } else {
                let new_count: i64 = cmd("HINCRBY")
                    .arg(&job_key)
                    .arg("delivery_count")
                    .arg(1)
                    .query_async(&mut *state_conn)
                    .await?;

                warn!(
                    job_id = %job_id,
                    delivery_count = %new_count,
                    "reclaimed stale message, delivery count incremented"
                );
            }
        }

        Ok(())
    }

    /// Spawn a background reaper task that periodically runs [`reclaim_stale`].
    ///
    /// The returned [`tokio::task::JoinHandle`] can be awaited or aborted to stop
    /// the reaper.
    pub fn start_reaper(&self, config: ReaperConfig) -> tokio::task::JoinHandle<()> {
        let conn = self.conn.clone();
        let stream_key = self.stream_key.clone();
        let group = self.group.clone();
        let consumer_name = self.consumer_name.clone();

        tokio::spawn(async move {
            let interval = Duration::from_secs(config.claim_interval_secs);

            let mut consumer = match StreamConsumer::new(
                conn.clone(),
                &stream_key,
                &group,
                &consumer_name,
            )
            .await
            {
                Ok(c) => c,
                Err(e) => {
                    tracing::error!(%e, "reaper: failed to create consumer");
                    return;
                }
            };
            let mut state_conn = conn;

            loop {
                tokio::time::sleep(interval).await;

                match consumer.reclaim_stale(&config, &mut state_conn).await {
                    Ok(()) => {
                        debug!(
                            stream = %stream_key,
                            group = %group,
                            "reaper cycle complete"
                        );
                    }
                    Err(e) => {
                        error!(%e, "reaper cycle failed");
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};

    async fn get_test_conn() -> ConnectionManager {
        let client = redis::Client::open("redis://127.0.0.1:6379/").unwrap();
        client.get_connection_manager().await.unwrap()
    }

    async fn cleanup(conn: &mut ConnectionManager, keys: &[&str]) {
        for k in keys {
            let _: () = cmd("DEL").arg(k).query_async(conn).await.unwrap();
        }
    }

    #[derive(Debug, Serialize, Deserialize, PartialEq)]
    struct TestPayload {
        msg: String,
        seq: u32,
    }

    #[tokio::test]
    async fn group_creation() {
        let stream = "test:consumer:group_creation";
        let group = "grp_group_creation";
        let mut conn = get_test_conn().await;

        let consumer = StreamConsumer::new(conn.clone(), stream, group, "c1")
            .await
            .expect("create consumer");

        // Creating again must not error (BUSYGROUP ignored).
        let again = StreamConsumer::new(conn.clone(), stream, group, "c1")
            .await
            .expect("idempotent create");

        // Verify group exists via XINFO GROUPS.
        let groups: redis::streams::StreamInfoGroupsReply = cmd("XINFO")
            .arg("GROUPS")
            .arg(stream)
            .query_async(&mut conn)
            .await
            .expect("xinfo groups");
        assert!(groups.groups.iter().any(|g| g.name == group));

        cleanup(&mut conn, &[stream]).await;
        drop(consumer);
        drop(again);
    }

    #[tokio::test]
    async fn produce_consume_ack() {
        let stream = "test:consumer:produce_consume_ack";
        let group = "grp_pca";
        let mut conn = get_test_conn().await;

        let mut producer = crate::producer::StreamProducer::new(conn.clone());
        let payload = TestPayload {
            msg: "hello".into(),
            seq: 1,
        };
        let id = producer.enqueue(stream, &payload).await.expect("enqueue");

        let mut consumer = StreamConsumer::new(conn.clone(), stream, group, "c1")
            .await
            .expect("consumer");

        let reply = consumer
            .next_message(2000)
            .await
            .expect("read")
            .expect("got message");
        let entry = &reply.keys[0].ids[0];
        assert_eq!(entry.id, id);
        let data: String = entry.get("data").expect("data field");
        let back: TestPayload = serde_json::from_str(&data).expect("deserialize");
        assert_eq!(back, payload);

        consumer.ack_message(&id).await.expect("ack");

        // After ack, no new messages.
        let none = consumer.next_message(500).await.expect("read again");
        assert!(none.is_none(), "no new messages after ack");

        cleanup(&mut conn, &[stream]).await;
    }

    #[tokio::test]
    async fn pending_count_zero_after_ack() {
        let stream = "test:consumer:pending_count";
        let group = "grp_pc";
        let mut conn = get_test_conn().await;

        let mut producer = crate::producer::StreamProducer::new(conn.clone());
        let id = producer
            .enqueue(
                stream,
                &TestPayload {
                    msg: "x".into(),
                    seq: 0,
                },
            )
            .await
            .expect("enqueue");

        let mut consumer = StreamConsumer::new(conn.clone(), stream, group, "c1")
            .await
            .expect("consumer");

        let _ = consumer
            .next_message(2000)
            .await
            .expect("read")
            .expect("msg");

        let pending = consumer.pending_count().await.expect("pending");
        assert_eq!(pending, 1, "one pending after read");

        consumer.ack_message(&id).await.expect("ack");

        let pending = consumer.pending_count().await.expect("pending after ack");
        assert_eq!(pending, 0, "zero pending after ack");

        cleanup(&mut conn, &[stream]).await;
    }

    #[tokio::test]
    async fn next_message_returns_none_on_empty() {
        let stream = "test:consumer:empty_none";
        let group = "grp_en";
        let mut conn = get_test_conn().await;

        let mut consumer = StreamConsumer::new(conn.clone(), stream, group, "c1")
            .await
            .expect("consumer");

        let none = consumer.next_message(200).await.expect("read");
        assert!(none.is_none(), "empty stream returns None");

        cleanup(&mut conn, &[stream]).await;
    }
}
