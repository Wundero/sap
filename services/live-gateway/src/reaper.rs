//! Unclaimed-session retention sweep.
//!
//! Periodically scans Redis for sessions in `closed` state whose `closed_at`
//! is older than the configured TTL, then deletes the recording and tombstones
//! the session as `expired`. Sessions in `awaiting_close_and_process` or
//! `submitted` are never expired (they are claimed or in-flight).

use std::path::PathBuf;
use std::time::Duration;

use redis::AsyncCommands;
use redis::aio::ConnectionManager;

/// How long the `expired` tombstone lives before Redis drops it (seconds).
const TOMBSTONE_TTL_SECONDS: u64 = 3600;

/// Background task that reaps expired unclaimed sessions.
pub struct SessionReaper {
    conn: ConnectionManager,
    shared_volume_root: PathBuf,
    ttl_seconds: u64,
    interval_seconds: u64,
}

impl SessionReaper {
    /// Create a reaper backed by the given connection manager.
    #[must_use]
    pub fn new(
        conn: ConnectionManager,
        shared_volume_root: PathBuf,
        ttl_seconds: u64,
        interval_seconds: u64,
    ) -> Self {
        Self {
            conn,
            shared_volume_root,
            ttl_seconds,
            interval_seconds,
        }
    }

    /// Run the sweep loop forever.
    pub async fn run(self) {
        loop {
            if let Err(e) = self.sweep_once().await {
                tracing::error!(%e, "retention sweep failed");
            }
            tokio::time::sleep(Duration::from_secs(self.interval_seconds)).await;
        }
    }

    /// Perform one sweep pass, returning the number of sessions expired.
    ///
    /// # Errors
    ///
    /// Returns an error if the Redis scan fails.
    pub async fn sweep_once(&self) -> anyhow::Result<usize> {
        let mut conn = self.conn.clone();
        let mut expired = 0usize;

        let mut cursor: u64 = 0;
        loop {
            let (next, keys): (u64, Vec<String>) = redis::cmd("SCAN")
                .arg(cursor)
                .arg("MATCH")
                .arg("session:*")
                .arg("COUNT")
                .arg(100)
                .query_async(&mut conn)
                .await?;
            for key in keys {
                if self.maybe_expire(&mut conn, &key).await? {
                    expired += 1;
                }
            }
            cursor = next;
            if cursor == 0 {
                break;
            }
        }

        Ok(expired)
    }

    /// Expire a single session if it is `closed` and past its TTL.
    ///
    /// Returns `true` if the session was expired.
    async fn maybe_expire(&self, conn: &mut ConnectionManager, key: &str) -> anyhow::Result<bool> {
        let key_type: String = redis::cmd("TYPE").arg(key).query_async(conn).await?;
        if key_type != "hash" {
            return Ok(false);
        }

        let state: Option<String> = conn.hget(key, "state").await?;
        if state.as_deref() != Some("closed") {
            return Ok(false);
        }

        let closed_at: Option<String> = conn.hget(key, "closed_at").await?;
        let Some(closed_at) = closed_at else {
            return Ok(false);
        };
        let closed_at = match closed_at.parse::<chrono::DateTime<chrono::Utc>>() {
            Ok(ts) => ts,
            Err(e) => {
                tracing::warn!(key, %e, "unparseable closed_at, skipping");
                return Ok(false);
            }
        };

        let age = chrono::Utc::now()
            .signed_duration_since(closed_at)
            .num_seconds();
        if age <= self.ttl_seconds as i64 {
            return Ok(false);
        }

        let session_id = key.trim_start_matches("session:");

        // Delete the recording (recording.raw + recording.wav) via the session dir.
        let recording_dir = self.shared_volume_root.join("live").join(session_id);
        match std::fs::remove_dir_all(&recording_dir) {
            Ok(()) => tracing::info!(%session_id, "expired session recording deleted"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tracing::debug!(%session_id, "recording already missing, continuing");
            }
            Err(e) => {
                tracing::warn!(%session_id, %e, "failed to delete recording, continuing");
            }
        }

        // Tombstone the session hash as expired with a TTL, and drop handoff/job keys.
        redis::cmd("HSET")
            .arg(key)
            .arg("state")
            .arg("expired")
            .query_async::<_, ()>(conn)
            .await?;
        redis::cmd("EXPIRE")
            .arg(key)
            .arg(TOMBSTONE_TTL_SECONDS)
            .query_async::<_, ()>(conn)
            .await?;
        for suffix in ["handoff", "job_id"] {
            redis::cmd("DEL")
                .arg(format!("session:{session_id}:{suffix}"))
                .query_async::<_, ()>(conn)
                .await?;
        }

        tracing::info!(%session_id, "session expired and cleaned up");
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{RollingCorrectionConfig, SessionConfig, SessionRecord, SessionState};
    use crate::session_store::SessionStore;
    use chrono::{Duration as ChronoDuration, Utc};

    async fn client() -> redis::Client {
        redis::Client::open("redis://127.0.0.1:6379/").unwrap()
    }

    async fn reaper(ttl_seconds: u64) -> (SessionReaper, tempfile::TempDir) {
        let conn = client().await.get_connection_manager().await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let reaper = SessionReaper::new(conn, dir.path().to_path_buf(), ttl_seconds, 1);
        (reaper, dir)
    }

    async fn store_session(
        sid: crate::session::SessionId,
        state: SessionState,
        closed_at: Option<chrono::DateTime<Utc>>,
    ) {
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

        if let Some(closed_at) = closed_at {
            let mut conn = client().await.get_connection_manager().await.unwrap();
            let _: () = redis::cmd("HSET")
                .arg(format!("session:{sid}"))
                .arg("closed_at")
                .arg(closed_at.to_rfc3339())
                .query_async(&mut conn)
                .await
                .unwrap();
        }
    }

    async fn load_state(sid: crate::session::SessionId) -> Option<SessionState> {
        let conn = client().await.get_connection_manager().await.unwrap();
        let store = SessionStore::new(conn);
        store.load_session(&sid).await.unwrap().map(|r| r.state)
    }

    async fn cleanup(sid: crate::session::SessionId) {
        let mut conn = client().await.get_connection_manager().await.unwrap();
        for suffix in ["", ":handoff", ":job_id"] {
            let _: () = redis::cmd("DEL")
                .arg(format!("session:{sid}{suffix}"))
                .query_async(&mut conn)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn expires_unclaimed_closed_session() {
        let (reaper, dir) = reaper(3600).await;
        let sid = crate::session::SessionId::new();
        store_session(
            sid,
            SessionState::Closed,
            Some(Utc::now() - ChronoDuration::hours(2)),
        )
        .await;

        let recording_dir = dir.path().join("live").join(sid.to_string());
        std::fs::create_dir_all(&recording_dir).unwrap();
        std::fs::write(recording_dir.join("recording.raw"), b"raw").unwrap();

        let expired = reaper.sweep_once().await.unwrap();
        assert_eq!(expired, 1);
        assert!(!recording_dir.exists(), "recording dir deleted");
        assert_eq!(load_state(sid).await, Some(SessionState::Expired));
        cleanup(sid).await;
    }

    #[tokio::test]
    async fn preserves_claimed_submitted_session() {
        let (reaper, dir) = reaper(3600).await;
        let sid = crate::session::SessionId::new();
        store_session(
            sid,
            SessionState::Submitted,
            Some(Utc::now() - ChronoDuration::hours(2)),
        )
        .await;

        let recording_dir = dir.path().join("live").join(sid.to_string());
        std::fs::create_dir_all(&recording_dir).unwrap();
        std::fs::write(recording_dir.join("recording.raw"), b"raw").unwrap();

        let expired = reaper.sweep_once().await.unwrap();
        assert_eq!(expired, 0);
        assert!(
            recording_dir.exists(),
            "submitted session recording preserved"
        );
        assert_eq!(load_state(sid).await, Some(SessionState::Submitted));
        cleanup(sid).await;
    }

    #[tokio::test]
    async fn preserves_awaiting_close_and_process_session() {
        let (reaper, _dir) = reaper(3600).await;
        let sid = crate::session::SessionId::new();
        store_session(
            sid,
            SessionState::AwaitingCloseAndProcess,
            Some(Utc::now() - ChronoDuration::hours(2)),
        )
        .await;

        let expired = reaper.sweep_once().await.unwrap();
        assert_eq!(expired, 0);
        assert_eq!(
            load_state(sid).await,
            Some(SessionState::AwaitingCloseAndProcess)
        );
        cleanup(sid).await;
    }

    #[tokio::test]
    async fn does_not_touch_open_sessions() {
        let (reaper, _dir) = reaper(3600).await;
        let sid = crate::session::SessionId::new();
        store_session(sid, SessionState::Open, None).await;

        let expired = reaper.sweep_once().await.unwrap();
        assert_eq!(expired, 0);
        assert_eq!(load_state(sid).await, Some(SessionState::Open));
        cleanup(sid).await;
    }

    #[tokio::test]
    async fn handles_missing_recording_file() {
        let (reaper, dir) = reaper(3600).await;
        let sid = crate::session::SessionId::new();
        store_session(
            sid,
            SessionState::Closed,
            Some(Utc::now() - ChronoDuration::hours(2)),
        )
        .await;

        let expired = reaper.sweep_once().await.unwrap();
        assert_eq!(expired, 1);
        assert_eq!(load_state(sid).await, Some(SessionState::Expired));
        let _ = dir;
        cleanup(sid).await;
    }

    #[tokio::test]
    async fn ttl_boundary_not_expired() {
        let (reaper, _dir) = reaper(3600).await;
        let sid = crate::session::SessionId::new();
        store_session(
            sid,
            SessionState::Closed,
            Some(Utc::now() - ChronoDuration::seconds(3600)),
        )
        .await;

        let expired = reaper.sweep_once().await.unwrap();
        assert_eq!(expired, 0, "exactly at TTL boundary is not expired");
        assert_eq!(load_state(sid).await, Some(SessionState::Closed));
        cleanup(sid).await;
    }

    #[tokio::test]
    async fn ignores_non_session_keys() {
        let (reaper, _dir) = reaper(3600).await;
        let sid = crate::session::SessionId::new();
        store_session(
            sid,
            SessionState::Closed,
            Some(Utc::now() - ChronoDuration::hours(2)),
        )
        .await;

        let mut conn = client().await.get_connection_manager().await.unwrap();
        let _: () = redis::cmd("SET")
            .arg(format!("session:{sid}:handoff"))
            .arg("{}")
            .query_async(&mut conn)
            .await
            .unwrap();

        let expired = reaper.sweep_once().await.unwrap();
        assert_eq!(expired, 1, "only the base session hash is expired");
        cleanup(sid).await;
    }
}
