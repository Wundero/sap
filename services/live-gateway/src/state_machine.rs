//! Atomic session state transitions backed by Redis WATCH/MULTI/EXEC.

use crate::session::{SessionId, SessionState};

/// Session state machine enforcing legal transitions atomically in Redis.
pub struct SessionStateMachine {
    client: redis::Client,
}

impl SessionStateMachine {
    /// Create a state machine backed by the given Redis client.
    #[must_use]
    pub fn new(client: redis::Client) -> Self {
        Self { client }
    }

    fn session_key(session_id: &SessionId) -> String {
        format!("session:{session_id}")
    }

    /// Atomically transition a session from `open` to `closed`.
    ///
    /// Uses Redis WATCH/MULTI/EXEC so concurrent transitions cannot race.
    /// Idempotent: returns `Ok` when the session is already `closed`.
    ///
    /// # Errors
    ///
    /// Returns an error if the session is missing, is in an unexpected state,
    /// or the transition is aborted by a concurrent modification.
    ///
    /// `WATCH` requires a dedicated, non-multiplexed connection. redis 0.25
    /// only exposes that via the deprecated [`redis::Client::get_tokio_connection`],
    /// so the deprecation is intentionally allowed here.
    #[allow(deprecated)]
    pub async fn transition_to_closed(&self, session_id: SessionId) -> anyhow::Result<()> {
        let key = Self::session_key(&session_id);
        let mut con = self.client.get_tokio_connection().await?;

        redis::cmd("WATCH")
            .arg(&key)
            .query_async::<_, ()>(&mut con)
            .await?;

        let current: Option<String> = redis::cmd("HGET")
            .arg(&key)
            .arg("state")
            .query_async(&mut con)
            .await?;

        match current.as_deref() {
            None => {
                redis::cmd("UNWATCH").query_async::<_, ()>(&mut con).await?;
                anyhow::bail!("session {session_id} not found");
            }
            Some("closed") => {
                redis::cmd("UNWATCH").query_async::<_, ()>(&mut con).await?;
                tracing::debug!(%session_id, "session already closed");
                return Ok(());
            }
            Some("open") => {}
            Some(other) => {
                redis::cmd("UNWATCH").query_async::<_, ()>(&mut con).await?;
                anyhow::bail!("cannot transition session {session_id} from {other} to closed");
            }
        }

        redis::cmd("MULTI").query_async::<_, ()>(&mut con).await?;
        redis::cmd("HSET")
            .arg(&key)
            .arg("state")
            .arg("closed")
            .query_async::<_, ()>(&mut con)
            .await?;
        let result: redis::Value = redis::cmd("EXEC").query_async(&mut con).await?;

        if result == redis::Value::Nil {
            anyhow::bail!("session {session_id} was modified concurrently, transition aborted");
        }

        tracing::info!(%session_id, "session transitioned to closed");
        Ok(())
    }

    /// Return `true` if `from` → `to` is a legal state transition.
    #[must_use]
    pub fn is_valid_transition(from: SessionState, to: SessionState) -> bool {
        matches!(
            (from, to),
            (SessionState::Open, SessionState::Closed)
                | (SessionState::Open, SessionState::AwaitingCloseAndProcess)
                | (SessionState::Closed, SessionState::Expired)
                | (SessionState::AwaitingCloseAndProcess, SessionState::Closed)
                | (SessionState::AwaitingCloseAndProcess, SessionState::Expired)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{RollingCorrectionConfig, SessionConfig, SessionRecord};
    use crate::session_store::SessionStore;
    use chrono::Utc;

    async fn client() -> redis::Client {
        redis::Client::open("redis://127.0.0.1:6379/").unwrap()
    }

    async fn store_open_session(sid: SessionId) {
        let conn = client().await.get_connection_manager().await.unwrap();
        let store = SessionStore::new(conn);
        let record = SessionRecord {
            session_id: sid,
            state: SessionState::Open,
            created_at: Utc::now(),
            access_token_hash: "hash".to_string(),
            config: SessionConfig {
                rolling_correction: RollingCorrectionConfig::default(),
                progressive_offline_quality: false,
            },
        };
        store.store_session(&record).await.unwrap();
    }

    async fn load_state(sid: SessionId) -> Option<SessionState> {
        let conn = client().await.get_connection_manager().await.unwrap();
        let store = SessionStore::new(conn);
        store.load_session(&sid).await.unwrap().map(|r| r.state)
    }

    async fn del(sid: SessionId) {
        let mut conn = client().await.get_connection_manager().await.unwrap();
        let _: () = redis::cmd("DEL")
            .arg(format!("session:{sid}"))
            .query_async(&mut conn)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn open_to_closed_transition_updates_redis() {
        let sid = SessionId::new();
        store_open_session(sid).await;
        let machine = SessionStateMachine::new(client().await);
        machine.transition_to_closed(sid).await.unwrap();
        assert_eq!(load_state(sid).await, Some(SessionState::Closed));
        del(sid).await;
    }

    #[tokio::test]
    async fn closed_transition_idempotent() {
        let sid = SessionId::new();
        store_open_session(sid).await;
        let machine = SessionStateMachine::new(client().await);
        machine.transition_to_closed(sid).await.unwrap();
        machine.transition_to_closed(sid).await.unwrap(); // second close is a no-op
        assert_eq!(load_state(sid).await, Some(SessionState::Closed));
        del(sid).await;
    }

    #[tokio::test]
    async fn session_not_found_errors() {
        let sid = SessionId::new();
        let machine = SessionStateMachine::new(client().await);
        assert!(machine.transition_to_closed(sid).await.is_err());
    }

    #[test]
    fn is_valid_transition_known_pairs() {
        assert!(SessionStateMachine::is_valid_transition(
            SessionState::Open,
            SessionState::Closed
        ));
        assert!(SessionStateMachine::is_valid_transition(
            SessionState::Open,
            SessionState::AwaitingCloseAndProcess
        ));
        assert!(SessionStateMachine::is_valid_transition(
            SessionState::Closed,
            SessionState::Expired
        ));
        assert!(SessionStateMachine::is_valid_transition(
            SessionState::AwaitingCloseAndProcess,
            SessionState::Closed
        ));
        assert!(SessionStateMachine::is_valid_transition(
            SessionState::AwaitingCloseAndProcess,
            SessionState::Expired
        ));
    }

    #[test]
    fn is_valid_transition_invalid_pairs() {
        assert!(!SessionStateMachine::is_valid_transition(
            SessionState::Expired,
            SessionState::Open
        ));
        assert!(!SessionStateMachine::is_valid_transition(
            SessionState::Closed,
            SessionState::Open
        ));
        assert!(!SessionStateMachine::is_valid_transition(
            SessionState::Open,
            SessionState::Open
        ));
        assert!(!SessionStateMachine::is_valid_transition(
            SessionState::Closed,
            SessionState::Closed
        ));
    }
}
