//! Durable rolling-correction state, windows, and correction events.

use std::time::Duration;

use sap_domain::{
    CorrectionEvent, CorrectionMode, ResourceOwner, RollingCorrectionConfig, SessionId, Utterance,
};
use serde_json::Value;
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use super::{Store, StoreError};

/// One claimed correction window ready for re-transcription.
#[derive(Debug, Clone)]
pub struct CorrectionWindowRecord {
    /// Window identifier.
    pub id: Uuid,
    /// Session owning the audio and transcript.
    pub session_id: SessionId,
    /// Tenant and app that own the session.
    pub owner: ResourceOwner,
    /// Inclusive start offset in milliseconds.
    pub start_ms: u64,
    /// Exclusive end offset in milliseconds.
    pub end_ms: u64,
    /// Stable utterance identifiers included in this window.
    pub utterance_ids: Vec<Uuid>,
    /// Fast-tier utterances included in this window.
    pub fast_utterances: Vec<Utterance>,
    /// Attempt count including this claim.
    pub attempts: i32,
    /// Maximum attempts allowed.
    pub max_attempts: i32,
    /// Age of the window in milliseconds when it was claimed.
    pub age_ms: i64,
}

/// Result of recording live turns into correction windows.
#[derive(Debug, Clone, Default)]
pub struct CorrectionEnqueueOutcome {
    /// Newly enqueued pending window identifiers.
    pub windows: Vec<Uuid>,
    /// Windows skipped because correction capacity was full.
    pub skipped: usize,
}

/// Live correction window counts for metrics and scaling signals.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CorrectionWindowCounts {
    /// Windows waiting to be claimed.
    pub pending: i64,
    /// Windows currently leased by a correction worker.
    pub running: i64,
}

impl Store {
    /// Records completed live utterances and queues correction windows when thresholds fire.
    ///
    /// Only whole utterances are accumulated, so a triggered window never cuts a turn.
    #[tracing::instrument(level = "debug", skip_all, fields(session_id = %session_id))]
    pub async fn record_live_turns(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        utterances: &[Utterance],
    ) -> Result<Vec<Uuid>, StoreError> {
        Ok(self
            .record_live_turns_limited(owner, session_id, utterances, None)
            .await?
            .windows)
    }

    /// Records completed live turns, skipping new windows when pending correction work is full.
    #[tracing::instrument(level = "debug", skip_all, fields(session_id = %session_id))]
    pub async fn record_live_turns_limited(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        utterances: &[Utterance],
        max_pending: Option<usize>,
    ) -> Result<CorrectionEnqueueOutcome, StoreError> {
        if utterances.is_empty() {
            return Ok(CorrectionEnqueueOutcome::default());
        }
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT status, policy FROM sessions \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3 FOR UPDATE",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| StoreError::NotFound("session not found".into()))?;
        let status: String = row.try_get("status")?;
        if status != "open" {
            tx.commit().await?;
            return Ok(CorrectionEnqueueOutcome::default());
        }
        let policy: Value = row.try_get("policy")?;
        let config = RollingCorrectionConfig::from_policy(&policy);
        if !config.enabled {
            tx.commit().await?;
            return Ok(CorrectionEnqueueOutcome::default());
        }
        let Some(mode) = config.mode else {
            tx.commit().await?;
            return Ok(CorrectionEnqueueOutcome::default());
        };
        sqlx::query(
            "INSERT INTO rolling_correction_state (session_id) VALUES ($1) \
             ON CONFLICT (session_id) DO NOTHING",
        )
        .bind(session_id.0)
        .execute(&mut *tx)
        .await?;
        let state = sqlx::query(
            "SELECT accumulated_ms, accumulated_turns, pending_utterances \
             FROM rolling_correction_state WHERE session_id = $1 FOR UPDATE",
        )
        .bind(session_id.0)
        .fetch_one(&mut *tx)
        .await?;
        let mut accumulated_ms =
            u64::try_from(state.try_get::<i64, _>("accumulated_ms")?).unwrap_or(0);
        let mut accumulated_turns =
            u32::try_from(state.try_get::<i32, _>("accumulated_turns")?).unwrap_or(0);
        let pending_value: Value = state.try_get("pending_utterances")?;
        let mut pending: Vec<Utterance> =
            serde_json::from_value(pending_value).map_err(|error| {
                StoreError::InvalidData(format!("invalid correction state: {error}"))
            })?;
        let mut windows = Vec::new();
        let mut skipped = 0_usize;

        for utterance in utterances {
            let inserted = sqlx::query(
                "INSERT INTO rolling_correction_turns (session_id, utterance_id) \
                 VALUES ($1, $2) ON CONFLICT DO NOTHING",
            )
            .bind(session_id.0)
            .bind(utterance.id)
            .execute(&mut *tx)
            .await?;
            if inserted.rows_affected() == 0 {
                continue;
            }
            accumulated_ms =
                accumulated_ms.saturating_add(utterance.end_ms.saturating_sub(utterance.start_ms));
            accumulated_turns = accumulated_turns.saturating_add(1);
            pending.push(utterance.clone());
            let fire = match mode {
                CorrectionMode::WindowLifetime {
                    window_lifetime_seconds,
                } => accumulated_ms >= window_lifetime_seconds.saturating_mul(1000),
                CorrectionMode::TurnCount { turn_count } => accumulated_turns >= turn_count,
            };
            if fire {
                let window_id = Uuid::now_v7();
                let capacity_full = match max_pending {
                    Some(max) => {
                        let active: i64 = sqlx::query_scalar(
                            "SELECT count(*) FROM correction_windows \
                             WHERE tenant_id = $1 AND app_id = $2 \
                               AND (status = 'pending' OR (status = 'leased' \
                                 AND (lease_expires_at >= now() OR attempts < max_attempts)))",
                        )
                        .bind(owner.tenant_id.0)
                        .bind(owner.app_id.0)
                        .fetch_one(&mut *tx)
                        .await?;
                        i64::try_from(max).is_ok_and(|max| active >= max)
                    }
                    None => false,
                };
                if capacity_full {
                    enqueue_correction_window(
                        &mut tx,
                        owner,
                        session_id,
                        window_id,
                        &pending,
                        "skipped",
                        Some("correction capacity full"),
                    )
                    .await?;
                    skipped += 1;
                } else {
                    enqueue_correction_window(
                        &mut tx, owner, session_id, window_id, &pending, "pending", None,
                    )
                    .await?;
                    windows.push(window_id);
                }
                pending.clear();
                accumulated_ms = 0;
                accumulated_turns = 0;
            }
        }
        let pending_json = serde_json::to_value(&pending)
            .map_err(|error| StoreError::InvalidData(error.to_string()))?;
        sqlx::query(
            "UPDATE rolling_correction_state \
             SET accumulated_ms = $2, accumulated_turns = $3, \
                 pending_utterances = $4, updated_at = now() \
             WHERE session_id = $1",
        )
        .bind(session_id.0)
        .bind(i64::try_from(accumulated_ms).unwrap_or(i64::MAX))
        .bind(i32::try_from(accumulated_turns).unwrap_or(i32::MAX))
        .bind(pending_json)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(CorrectionEnqueueOutcome { windows, skipped })
    }

    /// Claims the oldest pending control window for a correction worker.
    #[tracing::instrument(level = "debug", skip_all, fields(worker_id = %worker_id))]
    pub async fn claim_correction_window(
        &self,
        worker_id: &str,
        lease: Duration,
    ) -> Result<Option<CorrectionWindowRecord>, StoreError> {
        let lease_ms = i64::try_from(lease.as_millis()).unwrap_or(i64::MAX);
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE correction_windows \
             SET status = 'failed', \
                 last_error = COALESCE(last_error, 'correction attempts exhausted'), \
                 lease_owner = NULL, lease_expires_at = NULL, updated_at = now() \
             WHERE status = 'leased' AND lease_expires_at < now() \
               AND attempts >= max_attempts",
        )
        .execute(&mut *tx)
        .await?;
        let row = sqlx::query(
            "UPDATE correction_windows \
             SET status = 'leased', lease_owner = $1, \
                 lease_expires_at = now() + ($2::bigint * interval '1 millisecond'), \
                 attempts = attempts + 1, updated_at = now() \
             WHERE id = ( \
                 SELECT id FROM correction_windows \
                 WHERE attempts < max_attempts \
                   AND (status = 'pending' OR (status = 'leased' AND lease_expires_at < now())) \
                 ORDER BY created_at, id \
                 FOR UPDATE SKIP LOCKED \
                 LIMIT 1 \
             ) \
             RETURNING id, session_id, tenant_id, app_id, start_ms, end_ms, \
                       utterance_ids, fast_utterances, attempts, max_attempts, \
                       GREATEST(0, EXTRACT(EPOCH FROM (now() - created_at)) * 1000)::bigint \
                           AS age_ms",
        )
        .bind(worker_id)
        .bind(lease_ms)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let utterance_ids: Vec<Uuid> = row.try_get("utterance_ids")?;
        let fast_value: Value = row.try_get("fast_utterances")?;
        let fast_utterances: Vec<Utterance> =
            serde_json::from_value(fast_value).map_err(|error| {
                StoreError::InvalidData(format!("invalid correction window: {error}"))
            })?;
        Ok(Some(CorrectionWindowRecord {
            id: row.try_get("id")?,
            session_id: SessionId(row.try_get("session_id")?),
            owner: ResourceOwner {
                tenant_id: sap_domain::TenantId(row.try_get("tenant_id")?),
                app_id: sap_domain::AppId(row.try_get("app_id")?),
            },
            start_ms: u64::try_from(row.try_get::<i64, _>("start_ms")?).unwrap_or(0),
            end_ms: u64::try_from(row.try_get::<i64, _>("end_ms")?).unwrap_or(0),
            utterance_ids,
            fast_utterances,
            attempts: row.try_get("attempts")?,
            max_attempts: row.try_get("max_attempts")?,
            age_ms: row.try_get("age_ms")?,
        }))
    }

    /// Completes a claimed window and durably emits its correction event.
    ///
    /// A window whose session already has a final transcript is skipped so a late
    /// correction can never overwrite the final result.
    #[tracing::instrument(level = "debug", skip_all, fields(window_id = %window_id))]
    pub async fn complete_correction_window(
        &self,
        window_id: Uuid,
        worker_id: &str,
        event: Option<&CorrectionEvent>,
    ) -> Result<bool, StoreError> {
        self.complete_correction_window_with_usage(window_id, worker_id, event, None)
            .await
    }

    /// Completes a claimed correction window and appends usage in the same transaction.
    #[tracing::instrument(level = "debug", skip_all, fields(window_id = %window_id))]
    pub async fn complete_correction_window_with_usage(
        &self,
        window_id: Uuid,
        worker_id: &str,
        event: Option<&CorrectionEvent>,
        usage: Option<&crate::NewUsageRecord>,
    ) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT status, lease_owner, session_id, tenant_id, app_id \
             FROM correction_windows WHERE id = $1 FOR UPDATE",
        )
        .bind(window_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Ok(false);
        };
        let status: String = row.try_get("status")?;
        let lease_owner: Option<String> = row.try_get("lease_owner")?;
        if status != "leased" || lease_owner.as_deref() != Some(worker_id) {
            return Ok(false);
        }
        let session_id: Uuid = row.try_get("session_id")?;
        let tenant_id: Uuid = row.try_get("tenant_id")?;
        let app_id: Uuid = row.try_get("app_id")?;
        let has_final: bool = sqlx::query_scalar(
            "SELECT EXISTS ( \
                SELECT 1 FROM transcripts t \
                LEFT JOIN jobs j ON j.id = t.job_id \
                WHERE t.status = 'final' AND t.tenant_id = $2 AND t.app_id = $3 \
                  AND (t.session_id = $1 OR j.session_id = $1) \
            )",
        )
        .bind(session_id)
        .bind(tenant_id)
        .bind(app_id)
        .fetch_one(&mut *tx)
        .await?;
        if has_final {
            sqlx::query(
                "UPDATE correction_windows \
                 SET status = 'skipped', last_error = 'final transcript exists', \
                     lease_owner = NULL, lease_expires_at = NULL, updated_at = now() \
                 WHERE id = $1",
            )
            .bind(window_id)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(true);
        }
        let mut spans = None;
        if let Some(event) = event
            && !event.spans.is_empty()
        {
            let payload = serde_json::to_value(event)
                .map_err(|error| StoreError::InvalidData(error.to_string()))?;
            sqlx::query(
                "INSERT INTO recording_events \
                 (recording_id, event_type, payload, tenant_id, app_id) \
                 SELECT r.id, 'correction', $2, r.tenant_id, r.app_id \
                 FROM recordings r WHERE r.session_id = $1",
            )
            .bind(session_id)
            .bind(&payload)
            .execute(&mut *tx)
            .await?;
            spans = Some(payload.get("spans").cloned().unwrap_or(Value::Null));
        }
        sqlx::query(
            "UPDATE correction_windows \
             SET status = 'completed', spans = $2, last_error = NULL, \
                 lease_owner = NULL, lease_expires_at = NULL, updated_at = now() \
             WHERE id = $1",
        )
        .bind(window_id)
        .bind(spans)
        .execute(&mut *tx)
        .await?;
        if let Some(usage) = usage {
            crate::append_usage_tx(&mut tx, usage).await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Marks a claimed window failed without retrying the same GPU window.
    #[tracing::instrument(level = "debug", skip_all, fields(window_id = %window_id))]
    pub async fn fail_correction_window(
        &self,
        window_id: Uuid,
        worker_id: &str,
        error: &str,
    ) -> Result<(), StoreError> {
        self.fail_correction_window_with_usage(window_id, worker_id, error, None)
            .await
    }

    /// Marks a claimed window failed and appends overhead usage atomically.
    pub async fn fail_correction_window_with_usage(
        &self,
        window_id: Uuid,
        worker_id: &str,
        error: &str,
        usage: Option<&crate::NewUsageRecord>,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        let updated = sqlx::query(
            "UPDATE correction_windows \
             SET status = 'failed', last_error = $3, lease_owner = NULL, \
                 lease_expires_at = NULL, updated_at = now() \
             WHERE id = $1 AND lease_owner = $2 AND status = 'leased'",
        )
        .bind(window_id)
        .bind(worker_id)
        .bind(error.chars().take(1000).collect::<String>())
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() == 1
            && let Some(usage) = usage
        {
            crate::append_usage_tx(&mut tx, usage).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Marks a claimed correction window skipped without running the model.
    #[tracing::instrument(level = "debug", skip_all, fields(window_id = %window_id))]
    pub async fn skip_correction_window(
        &self,
        window_id: Uuid,
        worker_id: &str,
        reason: &str,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE correction_windows \
             SET status = 'skipped', last_error = $3, lease_owner = NULL, \
                 lease_expires_at = NULL, updated_at = now() \
             WHERE id = $1 AND lease_owner = $2 AND status = 'leased'",
        )
        .bind(window_id)
        .bind(worker_id)
        .bind(reason.chars().take(1000).collect::<String>())
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Counts pending and currently leased correction windows for metrics and scaling.
    pub async fn correction_window_counts(&self) -> Result<CorrectionWindowCounts, StoreError> {
        let row = sqlx::query(
            "SELECT count(*) FILTER (WHERE status = 'pending' \
                    OR (status = 'leased' AND lease_expires_at < now() \
                        AND attempts < max_attempts)) AS pending, \
                    count(*) FILTER (WHERE status = 'leased' \
                        AND lease_expires_at >= now()) AS running \
             FROM correction_windows",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(CorrectionWindowCounts {
            pending: row.try_get("pending")?,
            running: row.try_get("running")?,
        })
    }

    /// Checks whether a session already has a final transcript.
    pub async fn session_has_final_transcript(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
    ) -> Result<bool, StoreError> {
        let exists = sqlx::query_scalar(
            "SELECT EXISTS ( \
                SELECT 1 FROM transcripts t \
                LEFT JOIN jobs j ON j.id = t.job_id \
                WHERE t.status = 'final' AND t.tenant_id = $2 AND t.app_id = $3 \
                  AND (t.session_id = $1 OR j.session_id = $1) \
            )",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_one(&self.pool)
        .await?;
        Ok(exists)
    }
}

#[allow(clippy::too_many_arguments)]
async fn enqueue_correction_window(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    session_id: SessionId,
    window_id: Uuid,
    pending: &[Utterance],
    status: &str,
    last_error: Option<&str>,
) -> Result<(), StoreError> {
    let start_ms = pending.first().map_or(0, |utterance| utterance.start_ms);
    let end_ms = pending
        .last()
        .map_or(start_ms, |utterance| utterance.end_ms);
    let utterance_ids: Vec<Uuid> = pending.iter().map(|utterance| utterance.id).collect();
    let fast_utterances = serde_json::to_value(pending)
        .map_err(|error| StoreError::InvalidData(error.to_string()))?;
    sqlx::query(
        "INSERT INTO correction_windows \
         (id, session_id, tenant_id, app_id, start_ms, end_ms, utterance_ids, \
          fast_utterances, status, last_error) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(window_id)
    .bind(session_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .bind(i64::try_from(start_ms).unwrap_or(i64::MAX))
    .bind(i64::try_from(end_ms).unwrap_or(i64::MAX))
    .bind(&utterance_ids)
    .bind(fast_utterances)
    .bind(status)
    .bind(last_error)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
