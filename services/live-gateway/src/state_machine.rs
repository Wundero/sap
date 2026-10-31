//! Atomic session state transitions backed by Redis WATCH/MULTI/EXEC.

use crate::session::{SessionId, SessionState};

/// Result of a [`SessionStateMachine::close_session`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseOutcome {
    /// Session was `open` and is now `closed`; no handoff is pending.
    Closed,
    /// Session was `awaiting_close_and_process` and is now `submitted`;
    /// the caller must fire the async handoff.
    AwaitingHandoff,
    /// Session was already terminal (`closed`/`submitted`/`expired`); no-op.
    NoOp,
    /// Session does not exist.
    NotFound,
}

/// Result of a [`SessionStateMachine`] single-target transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionOutcome {
    /// The state changed to the target.
    Transitioned,
    /// The session was already in the target state.
    AlreadyInTarget,
    /// Session does not exist.
    NotFound,
}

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

    /// Atomically transition a session to its terminal state on close.
    ///
    /// `open` sessions become `closed` (recording retained for a later
    /// submit). `awaiting_close_and_process` sessions become `submitted`, and
    /// the caller must fire the async handoff. The decision is made atomically
    /// so two concurrent closes can only ever produce a single handoff.
    ///
    /// `WATCH` requires a dedicated, non-multiplexed connection. redis 0.25
    /// only exposes that via the deprecated [`redis::Client::get_tokio_connection`],
    /// so the deprecation is intentionally allowed here.
    #[allow(deprecated)]
    pub async fn close_session(&self, session_id: SessionId) -> anyhow::Result<CloseOutcome> {
        let key = Self::session_key(&session_id);
        let mut con = self.client.get_tokio_connection().await?;

        for _ in 0..3 {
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
                    return Ok(CloseOutcome::NotFound);
                }
                Some("open") => {
                    redis::cmd("MULTI").query_async::<_, ()>(&mut con).await?;
                    redis::cmd("HSET")
                        .arg(&key)
                        .arg("state")
                        .arg("closed")
                        .query_async::<_, ()>(&mut con)
                        .await?;
                    redis::cmd("HSET")
                        .arg(&key)
                        .arg("closed_at")
                        .arg(chrono::Utc::now().to_rfc3339())
                        .query_async::<_, ()>(&mut con)
                        .await?;
                    let result: redis::Value = redis::cmd("EXEC").query_async(&mut con).await?;
                    if result == redis::Value::Nil {
                        continue;
                    }
                    tracing::info!(%session_id, "session transitioned to closed");
                    return Ok(CloseOutcome::Closed);
                }
                Some("awaiting_close_and_process") => {
                    redis::cmd("MULTI").query_async::<_, ()>(&mut con).await?;
                    redis::cmd("HSET")
                        .arg(&key)
                        .arg("state")
                        .arg("submitted")
                        .query_async::<_, ()>(&mut con)
                        .await?;
                    let result: redis::Value = redis::cmd("EXEC").query_async(&mut con).await?;
                    if result == redis::Value::Nil {
                        continue;
                    }
                    tracing::info!(%session_id, "session transitioned to submitted on close");
                    return Ok(CloseOutcome::AwaitingHandoff);
                }
                Some("closed" | "submitted" | "expired") => {
                    redis::cmd("UNWATCH").query_async::<_, ()>(&mut con).await?;
                    tracing::debug!(%session_id, "session already terminal, no close transition");
                    return Ok(CloseOutcome::NoOp);
                }
                Some(other) => {
                    redis::cmd("UNWATCH").query_async::<_, ()>(&mut con).await?;
                    anyhow::bail!("cannot close session {session_id} in state {other}");
                }
            }
        }

        anyhow::bail!("session {session_id} was modified concurrently too many times")
    }

    /// Atomically transition a session from `open` to `awaiting_close_and_process`.
    ///
    /// Idempotent: returns [`TransitionOutcome::AlreadyInTarget`] when the
    /// session is already awaiting close-and-process.
    #[allow(deprecated)]
    pub async fn transition_to_awaiting(
        &self,
        session_id: SessionId,
    ) -> anyhow::Result<TransitionOutcome> {
        self.transition_single(session_id, "awaiting_close_and_process", &["open"])
            .await
    }

    /// Atomically transition a session from `closed` to `submitted`.
    ///
    /// Idempotent: returns [`TransitionOutcome::AlreadyInTarget`] when the
    /// session is already submitted.
    #[allow(deprecated)]
    pub async fn transition_closed_to_submitted(
        &self,
        session_id: SessionId,
    ) -> anyhow::Result<TransitionOutcome> {
        self.transition_single(session_id, "submitted", &["closed"])
            .await
    }

    /// Shared WATCH/MULTI/EXEC single-target transition.
    #[allow(deprecated)]
    async fn transition_single(
        &self,
        session_id: SessionId,
        target: &str,
        allowed_from: &[&str],
    ) -> anyhow::Result<TransitionOutcome> {
        let key = Self::session_key(&session_id);
        let mut con = self.client.get_tokio_connection().await?;

        for _ in 0..3 {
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
                    return Ok(TransitionOutcome::NotFound);
                }
                Some(s) if s == target => {
                    redis::cmd("UNWATCH").query_async::<_, ()>(&mut con).await?;
                    return Ok(TransitionOutcome::AlreadyInTarget);
                }
                Some(s) if allowed_from.contains(&s) => {
                    redis::cmd("MULTI").query_async::<_, ()>(&mut con).await?;
                    redis::cmd("HSET")
                        .arg(&key)
                        .arg("state")
                        .arg(target)
                        .query_async::<_, ()>(&mut con)
                        .await?;
                    let result: redis::Value = redis::cmd("EXEC").query_async(&mut con).await?;
                    if result == redis::Value::Nil {
                        continue;
                    }
                    return Ok(TransitionOutcome::Transitioned);
                }
                Some(other) => {
                    redis::cmd("UNWATCH").query_async::<_, ()>(&mut con).await?;
                    anyhow::bail!(
                        "cannot transition session {session_id} from {other} to {target}"
                    );
                }
            }
        }

        anyhow::bail!("session {session_id} was modified concurrently too many times")
    }

    /// Return `true` if `from` → `to` is a legal state transition.
    #[must_use]
    pub fn is_valid_transition(from: SessionState, to: SessionState) -> bool {
        matches!(
            (from, to),
            (SessionState::Open, SessionState::Closed)
                | (SessionState::Open, SessionState::AwaitingCloseAndProcess)
                | (
                    SessionState::AwaitingCloseAndProcess,
                    SessionState::Submitted
                )
                | (SessionState::Closed, SessionState::Submitted)
                | (SessionState::Closed, SessionState::Expired)
                | (SessionState::Submitted, SessionState::Expired)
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

    async fn store_session_with_state(sid: SessionId, state: SessionState) {
        let conn = client().await.get_connection_manager().await.unwrap();
        let store = SessionStore::new(conn);
        let record = SessionRecord {
            session_id: sid,
            state,
            created_at: Utc::now(),
            access_token_hash: "hash".to_string(),
            config: SessionConfig {
                rolling_correction: RollingCorrectionConfig::default(),
                progressive_offline_quality: false,
                usage_context: sap_core::usage::UsageContext::default(),
            },
        };
        store.store_session(&record).await.unwrap();
    }

    async fn store_open_session(sid: SessionId) {
        store_session_with_state(sid, SessionState::Open).await;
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
    async fn close_open_session_transitions_to_closed() {
        let sid = SessionId::new();
        store_open_session(sid).await;
        let machine = SessionStateMachine::new(client().await);
        let outcome = machine.close_session(sid).await.unwrap();
        assert_eq!(outcome, CloseOutcome::Closed);
        assert_eq!(load_state(sid).await, Some(SessionState::Closed));
        del(sid).await;
    }

    #[tokio::test]
    async fn close_awaiting_session_transitions_to_submitted() {
        let sid = SessionId::new();
        store_session_with_state(sid, SessionState::AwaitingCloseAndProcess).await;
        let machine = SessionStateMachine::new(client().await);
        let outcome = machine.close_session(sid).await.unwrap();
        assert_eq!(outcome, CloseOutcome::AwaitingHandoff);
        assert_eq!(load_state(sid).await, Some(SessionState::Submitted));
        del(sid).await;
    }

    #[tokio::test]
    async fn close_session_idempotent() {
        let sid = SessionId::new();
        store_open_session(sid).await;
        let machine = SessionStateMachine::new(client().await);
        assert_eq!(
            machine.close_session(sid).await.unwrap(),
            CloseOutcome::Closed
        );
        assert_eq!(
            machine.close_session(sid).await.unwrap(),
            CloseOutcome::NoOp
        );
        assert_eq!(load_state(sid).await, Some(SessionState::Closed));
        del(sid).await;
    }

    #[tokio::test]
    async fn close_session_not_found() {
        let sid = SessionId::new();
        let machine = SessionStateMachine::new(client().await);
        assert_eq!(
            machine.close_session(sid).await.unwrap(),
            CloseOutcome::NotFound
        );
    }

    #[tokio::test]
    async fn close_session_writes_closed_at() {
        let sid = SessionId::new();
        store_open_session(sid).await;
        let machine = SessionStateMachine::new(client().await);
        machine.close_session(sid).await.unwrap();

        let mut conn = client().await.get_connection_manager().await.unwrap();
        let closed_at: Option<String> = redis::cmd("HGET")
            .arg(format!("session:{sid}"))
            .arg("closed_at")
            .query_async(&mut conn)
            .await
            .unwrap();
        assert!(closed_at.is_some(), "closed_at written on close");
        del(sid).await;
    }

    #[tokio::test]
    async fn transition_to_awaiting_from_open() {
        let sid = SessionId::new();
        store_open_session(sid).await;
        let machine = SessionStateMachine::new(client().await);
        assert_eq!(
            machine.transition_to_awaiting(sid).await.unwrap(),
            TransitionOutcome::Transitioned
        );
        assert_eq!(
            load_state(sid).await,
            Some(SessionState::AwaitingCloseAndProcess)
        );
        del(sid).await;
    }

    #[tokio::test]
    async fn transition_to_awaiting_idempotent() {
        let sid = SessionId::new();
        store_session_with_state(sid, SessionState::AwaitingCloseAndProcess).await;
        let machine = SessionStateMachine::new(client().await);
        assert_eq!(
            machine.transition_to_awaiting(sid).await.unwrap(),
            TransitionOutcome::AlreadyInTarget
        );
        del(sid).await;
    }

    #[tokio::test]
    async fn transition_closed_to_submitted_from_closed() {
        let sid = SessionId::new();
        store_session_with_state(sid, SessionState::Closed).await;
        let machine = SessionStateMachine::new(client().await);
        assert_eq!(
            machine.transition_closed_to_submitted(sid).await.unwrap(),
            TransitionOutcome::Transitioned
        );
        assert_eq!(load_state(sid).await, Some(SessionState::Submitted));
        del(sid).await;
    }

    #[tokio::test]
    async fn transition_closed_to_submitted_idempotent() {
        let sid = SessionId::new();
        store_session_with_state(sid, SessionState::Submitted).await;
        let machine = SessionStateMachine::new(client().await);
        assert_eq!(
            machine.transition_closed_to_submitted(sid).await.unwrap(),
            TransitionOutcome::AlreadyInTarget
        );
        del(sid).await;
    }

    #[tokio::test]
    async fn transition_single_not_found() {
        let sid = SessionId::new();
        let machine = SessionStateMachine::new(client().await);
        assert_eq!(
            machine.transition_to_awaiting(sid).await.unwrap(),
            TransitionOutcome::NotFound
        );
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
            SessionState::AwaitingCloseAndProcess,
            SessionState::Submitted
        ));
        assert!(SessionStateMachine::is_valid_transition(
            SessionState::Closed,
            SessionState::Submitted
        ));
        assert!(SessionStateMachine::is_valid_transition(
            SessionState::Closed,
            SessionState::Expired
        ));
        assert!(SessionStateMachine::is_valid_transition(
            SessionState::Submitted,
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
            SessionState::AwaitingCloseAndProcess,
            SessionState::Closed
        ));
    }
}
