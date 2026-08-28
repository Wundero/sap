//! Minimal byte-cache backed by Redis strings with TTL support.

use redis::aio::ConnectionManager;
use redis::{AsyncCommands, RedisResult};

/// A byte cache keyed by string, storing raw bytes with an expiry.
pub struct Cache {
    conn: ConnectionManager,
}

impl Cache {
    /// Create a cache backed by the given connection manager.
    #[must_use]
    pub fn new(conn: ConnectionManager) -> Self {
        Self { conn }
    }

    /// Fetch the raw bytes stored at `key`, or `None` when absent.
    pub async fn get(&mut self, key: &str) -> RedisResult<Option<Vec<u8>>> {
        self.conn.get(key).await
    }

    /// Store `value` at `key`, expiring after `ttl_seconds`.
    pub async fn set(&mut self, key: &str, value: &[u8], ttl_seconds: u64) -> RedisResult<()> {
        self.conn.set_ex(key, value, ttl_seconds).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use redis::cmd;

    async fn get_test_conn() -> ConnectionManager {
        let client = redis::Client::open("redis://127.0.0.1:6379/").unwrap();
        client.get_connection_manager().await.unwrap()
    }

    #[tokio::test]
    async fn set_and_get_roundtrip() {
        let mut conn = get_test_conn().await;
        let mut cache = Cache::new(conn.clone());
        let key = "test:cache:roundtrip";

        assert!(cache.get(key).await.unwrap().is_none());
        cache.set(key, b"hello", 60).await.unwrap();
        assert_eq!(cache.get(key).await.unwrap(), Some(b"hello".to_vec()));

        let _: () = cmd("DEL").arg(key).query_async(&mut conn).await.unwrap();
    }

    #[tokio::test]
    async fn missing_key_returns_none() {
        let conn = get_test_conn().await;
        let mut cache = Cache::new(conn.clone());
        assert!(cache.get("test:cache:nope").await.unwrap().is_none());
    }
}
