//! Redis stream producer that enqueues JSON payloads via XADD.

use redis::aio::ConnectionManager;
use redis::{RedisResult, cmd};
use serde::Serialize;

/// A producer that appends JSON-serialized payloads to Redis streams.
///
/// Each [`StreamProducer::enqueue`] call runs `XADD ... MAXLEN ~ 10000`
/// so the stream is bounded to approximately ten thousand entries.
pub struct StreamProducer {
    conn: ConnectionManager,
}

impl StreamProducer {
    /// Create a producer backed by the given connection manager.
    pub fn new(conn: ConnectionManager) -> Self {
        Self { conn }
    }

    /// Enqueue a serializable payload onto `stream_key`.
    ///
    /// The payload is JSON-serialized and stored in the `data` field.
    /// Returns the generated stream entry id.
    pub async fn enqueue<T: Serialize>(
        &mut self,
        stream_key: &str,
        payload: &T,
    ) -> RedisResult<String> {
        let data = serde_json::to_string(payload).map_err(|e| {
            redis::RedisError::from((redis::ErrorKind::TypeError, "serialization", e.to_string()))
        })?;
        let id: String = cmd("XADD")
            .arg(stream_key)
            .arg("MAXLEN")
            .arg("~")
            .arg("10000")
            .arg("*")
            .arg("data")
            .arg(&data)
            .query_async(&mut self.conn)
            .await?;
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use redis::cmd;
    use serde::Deserialize;

    async fn get_test_conn() -> ConnectionManager {
        let client = redis::Client::open("redis://127.0.0.1:6379/").unwrap();
        client.get_connection_manager().await.unwrap()
    }

    #[derive(Debug, Serialize, Deserialize, PartialEq)]
    struct TestPayload {
        msg: String,
        seq: u32,
    }

    #[tokio::test]
    async fn produce_and_consume_roundtrip() {
        let stream = "test:producer:roundtrip";
        let group = "grp_rt";
        let mut conn = get_test_conn().await;

        let mut producer = StreamProducer::new(conn.clone());
        let payload = TestPayload {
            msg: "roundtrip".into(),
            seq: 42,
        };
        let id = producer.enqueue(stream, &payload).await.expect("enqueue");
        assert!(!id.is_empty());

        let mut consumer = crate::consumer::StreamConsumer::new(conn.clone(), stream, group, "c1")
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

        let _: () = cmd("DEL").arg(stream).query_async(&mut conn).await.unwrap();
    }
}
