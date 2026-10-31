//! Redis-backed session store.

use std::collections::HashMap;

use redis::aio::ConnectionManager;

use crate::session::{SessionConfig, SessionId, SessionRecord, SessionState};

/// Compute the lowercase hex SHA-256 of an access token string.
#[must_use]
pub fn hash_access_token(token: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

/// Map a [`SessionState`] to its Redis wire representation.
fn state_str(state: SessionState) -> &'static str {
    match state {
        SessionState::Open => "open",
        SessionState::Closed => "closed",
        SessionState::AwaitingCloseAndProcess => "awaiting_close_and_process",
        SessionState::Submitted => "submitted",
        SessionState::Expired => "expired",
    }
}

/// Parse a Redis wire representation back into a [`SessionState`].
fn parse_state(s: &str) -> anyhow::Result<SessionState> {
    match s {
        "open" => Ok(SessionState::Open),
        "closed" => Ok(SessionState::Closed),
        "awaiting_close_and_process" => Ok(SessionState::AwaitingCloseAndProcess),
        "submitted" => Ok(SessionState::Submitted),
        "expired" => Ok(SessionState::Expired),
        other => anyhow::bail!("unknown session state: {other}"),
    }
}

/// Redis hash-backed session store, keyed `session:{session_id}`.
///
/// Fields: `state`, `created_at` (RFC3339), `access_token_hash`, `config` (JSON).
pub struct SessionStore {
    conn: ConnectionManager,
}

impl SessionStore {
    /// Create a store backed by the given connection manager.
    #[must_use]
    pub fn new(conn: ConnectionManager) -> Self {
        Self { conn }
    }

    fn key(session_id: &SessionId) -> String {
        format!("session:{session_id}")
    }

    /// Persist a session record as a Redis hash.
    ///
    /// # Errors
    ///
    /// Returns an error if any field write fails.
    pub async fn store_session(&self, record: &SessionRecord) -> anyhow::Result<()> {
        let key = Self::key(&record.session_id);
        let mut conn = self.conn.clone();
        let config_json = serde_json::to_string(&record.config)?;
        redis::cmd("HSET")
            .arg(&key)
            .arg("state")
            .arg(state_str(record.state))
            .arg("created_at")
            .arg(record.created_at.to_rfc3339())
            .arg("access_token_hash")
            .arg(&record.access_token_hash)
            .arg("config")
            .arg(&config_json)
            .query_async::<_, ()>(&mut conn)
            .await?;
        Ok(())
    }

    /// Load a session record from Redis, or `None` when the hash is absent.
    ///
    /// # Errors
    ///
    /// Returns an error if the read fails or a field is malformed.
    pub async fn load_session(
        &self,
        session_id: &SessionId,
    ) -> anyhow::Result<Option<SessionRecord>> {
        let key = Self::key(session_id);
        let mut conn = self.conn.clone();
        let fields: HashMap<String, String> = redis::cmd("HGETALL")
            .arg(&key)
            .query_async(&mut conn)
            .await?;
        if fields.is_empty() {
            return Ok(None);
        }

        let state = fields
            .get("state")
            .map(|s| parse_state(s))
            .transpose()?
            .ok_or_else(|| anyhow::anyhow!("session hash missing 'state' field"))?;

        let created_at = fields
            .get("created_at")
            .map(|s| s.parse::<chrono::DateTime<chrono::Utc>>())
            .transpose()
            .map_err(|e| anyhow::anyhow!("invalid created_at: {e}"))?
            .ok_or_else(|| anyhow::anyhow!("session hash missing 'created_at' field"))?;

        let access_token_hash = fields
            .get("access_token_hash")
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("session hash missing 'access_token_hash' field"))?;

        let config = fields
            .get("config")
            .map(|s| serde_json::from_str::<SessionConfig>(s))
            .transpose()
            .map_err(|e| anyhow::anyhow!("invalid config JSON: {e}"))?
            .ok_or_else(|| anyhow::anyhow!("session hash missing 'config' field"))?;

        Ok(Some(SessionRecord {
            session_id: *session_id,
            state,
            created_at,
            access_token_hash,
            config,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{RollingCorrectionConfig, RollingCorrectionMode};
    use chrono::Utc;

    async fn get_store() -> SessionStore {
        let client = redis::Client::open("redis://127.0.0.1:6379/").unwrap();
        let conn = client.get_connection_manager().await.unwrap();
        SessionStore::new(conn)
    }

    async fn del_key(sid: &SessionId) {
        let client = redis::Client::open("redis://127.0.0.1:6379/").unwrap();
        let mut conn = client.get_connection_manager().await.unwrap();
        let _: () = redis::cmd("DEL")
            .arg(format!("session:{sid}"))
            .query_async(&mut conn)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn store_and_load_roundtrip() {
        let store = get_store().await;
        let record = SessionRecord {
            session_id: SessionId::new(),
            state: SessionState::Open,
            created_at: Utc::now(),
            access_token_hash: hash_access_token("token-abc"),
            config: SessionConfig {
                rolling_correction: RollingCorrectionConfig {
                    enabled: true,
                    mode: Some(RollingCorrectionMode::WindowLifetime),
                    window_lifetime_seconds: Some(60),
                    turn_count: None,
                },
                progressive_offline_quality: false,
                usage_context: sap_core::usage::UsageContext::default(),
            },
        };
        store.store_session(&record).await.unwrap();
        let loaded = store
            .load_session(&record.session_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(loaded.session_id, record.session_id);
        assert_eq!(loaded.state, record.state);
        assert_eq!(loaded.access_token_hash, record.access_token_hash);
        assert_eq!(loaded.config, record.config);
        let delta = (loaded.created_at - record.created_at).num_seconds().abs();
        assert!(delta <= 1, "created_at round-trips within 1s");
        del_key(&record.session_id).await;
    }

    #[tokio::test]
    async fn load_nonexistent_returns_none() {
        let store = get_store().await;
        let sid = SessionId::new();
        assert!(store.load_session(&sid).await.unwrap().is_none());
    }
}
