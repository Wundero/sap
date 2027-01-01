//! App-scoped privacy export/deletion jobs, retention pruning, and user
//! attribution cleanup.

use std::collections::BTreeSet;
use std::time::Duration;

use sap_domain::{AppId, AudioObject, AudioObjectId, ResourceOwner, TenantId};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use crate::storage::StorageObjectRecord;
use crate::{MultipartUploadRecord, PrunedObjects, Store, StoreError};

/// One asynchronous app-scoped privacy export or deletion job.
#[derive(Debug, Clone)]
pub struct PrivacyJobRecord {
    /// Job identifier.
    pub id: Uuid,
    /// Owning tenant.
    pub tenant_id: TenantId,
    /// Owning app.
    pub app_id: AppId,
    /// Export or deletion.
    pub kind: String,
    /// App-local user reference while the job is active; cleared when deletion completes.
    pub user_ref: Option<String>,
    /// Stable internal sap user id targeted by the job.
    pub target_user_id: Uuid,
    /// Pending, running, completed, or failed.
    pub status: String,
    /// Attempts claimed.
    pub attempts: i32,
    /// Stored export archive or deletion summary.
    pub result: Option<Value>,
    /// Last failure message.
    pub error: Option<String>,
    /// Creation time.
    pub created_at: String,
    /// Last status time.
    pub updated_at: String,
    /// Completion time, when finished.
    pub completed_at: Option<String>,
}

/// A resolved short-lived privacy export audio link.
#[derive(Debug, Clone)]
pub struct PrivacyAudioLinkRecord {
    /// Owning tenant.
    pub tenant_id: TenantId,
    /// Owning app.
    pub app_id: AppId,
    /// Export job that issued the link.
    pub job_id: Uuid,
    /// Audio object to stream.
    pub audio_id: AudioObjectId,
}

/// Content removed from storage during a user deletion attempt.
#[derive(Debug, Clone, Default)]
pub struct UserDeletionPlan {
    /// Active metered objects attributed to the user.
    pub storage: Vec<StorageObjectRecord>,
    /// Active multipart uploads attributed to the user.
    pub multipart: Vec<MultipartUploadRecord>,
}

impl UserDeletionPlan {
    /// Returns every storage key that must be removed, deduplicated.
    #[must_use]
    pub fn keys(&self) -> BTreeSet<(String, String)> {
        self.storage
            .iter()
            .map(|object| (object.destination.clone(), object.object_key.clone()))
            .collect()
    }
}

fn job_from_row(row: &sqlx::postgres::PgRow) -> Result<PrivacyJobRecord, StoreError> {
    Ok(PrivacyJobRecord {
        id: row.try_get("id")?,
        tenant_id: TenantId(row.try_get("tenant_id")?),
        app_id: AppId(row.try_get("app_id")?),
        kind: row.try_get("kind")?,
        user_ref: row.try_get("user_ref")?,
        target_user_id: row.try_get("target_user_id")?,
        status: row.try_get("status")?,
        attempts: row.try_get("attempts")?,
        result: row.try_get("result")?,
        error: row.try_get("error")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        completed_at: row.try_get("completed_at")?,
    })
}

/// Hashes a privacy audio link token.
#[must_use]
pub fn privacy_link_hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

fn new_link_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

impl Store {
    /// Creates a privacy job inside an existing transaction.
    pub async fn create_privacy_job_tx(
        tx: &mut Transaction<'_, Postgres>,
        owner: ResourceOwner,
        kind: &str,
        user_ref: &str,
        target_user_id: Uuid,
    ) -> Result<PrivacyJobRecord, StoreError> {
        if !matches!(kind, "export" | "deletion") {
            return Err(StoreError::Validation("invalid privacy job kind".into()));
        }
        if user_ref.trim().is_empty() || user_ref.chars().count() > 512 {
            return Err(StoreError::Validation(
                "user reference must contain 1 to 512 characters".into(),
            ));
        }
        let row = sqlx::query("INSERT INTO privacy_jobs (id, tenant_id, app_id, kind, user_ref, target_user_id, status) VALUES ($1, $2, $3, $4, $5, $6, 'pending') RETURNING id, tenant_id, app_id, kind, user_ref, target_user_id, status, attempts, result, error, to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS created_at, to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS updated_at, to_char(completed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS completed_at")
        .bind(Uuid::now_v7())
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(kind)
        .bind(user_ref)
        .bind(target_user_id)
        .fetch_one(&mut **tx)
        .await?;
        job_from_row(&row)
    }

    /// Creates a privacy job and resolves the app's user mapping when needed.
    pub async fn create_privacy_job(
        &self,
        owner: ResourceOwner,
        kind: &str,
        user_ref: &str,
    ) -> Result<PrivacyJobRecord, StoreError> {
        let mut tx = self.pool.begin().await?;
        let target_user_id = crate::resolve_app_user_in_tx(&mut tx, owner, user_ref).await?;
        let job =
            Self::create_privacy_job_tx(&mut tx, owner, kind, user_ref, target_user_id).await?;
        tx.commit().await?;
        Ok(job)
    }

    /// Returns a privacy job belonging to the caller's app.
    pub async fn get_privacy_job(
        &self,
        owner: ResourceOwner,
        id: Uuid,
    ) -> Result<Option<PrivacyJobRecord>, StoreError> {
        let row = sqlx::query("SELECT id, tenant_id, app_id, kind, user_ref, target_user_id, status, attempts, result, error, to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS created_at, to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS updated_at, to_char(completed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS completed_at FROM privacy_jobs WHERE id = $1 AND tenant_id = $2 AND app_id = $3")
        .bind(id)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(job_from_row).transpose()
    }

    /// Returns an active deletion job for an app user reference, if one exists.
    pub async fn active_privacy_deletion(
        &self,
        owner: ResourceOwner,
        user_ref: &str,
    ) -> Result<Option<PrivacyJobRecord>, StoreError> {
        let row = sqlx::query("SELECT id, tenant_id, app_id, kind, user_ref, target_user_id, status, attempts, result, error, to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS created_at, to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS updated_at, to_char(completed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS completed_at FROM privacy_jobs WHERE tenant_id = $1 AND app_id = $2 AND kind = 'deletion' AND user_ref = $3 AND status IN ('pending', 'running') ORDER BY created_at DESC LIMIT 1")
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(job_from_row).transpose()
    }

    /// Returns whether new work for an app user reference must be blocked while deletion runs.
    pub async fn user_deletion_pending(
        &self,
        owner: ResourceOwner,
        user_ref: &str,
    ) -> Result<bool, StoreError> {
        let pending = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM privacy_jobs WHERE tenant_id = $1 AND app_id = $2 AND kind = 'deletion' AND user_ref = $3 AND status IN ('pending', 'running'))",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .fetch_one(&self.pool)
        .await?;
        Ok(pending)
    }

    /// Claims a specific privacy job for a worker lease.
    pub async fn claim_privacy_job_by_id(
        &self,
        id: Uuid,
        worker: &str,
        lease_seconds: i64,
    ) -> Result<Option<PrivacyJobRecord>, StoreError> {
        if lease_seconds <= 0 {
            return Err(StoreError::Validation(
                "privacy lease must be positive".into(),
            ));
        }
        let row = sqlx::query("UPDATE privacy_jobs SET status = 'running', attempts = attempts + 1, lease_owner = $2, lease_expires_at = now() + ($3 * interval '1 second'), updated_at = now() WHERE id = $1 AND (status = 'pending' OR (status = 'running' AND lease_expires_at <= now())) RETURNING id, tenant_id, app_id, kind, user_ref, target_user_id, status, attempts, result, error, to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS created_at, to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS updated_at, to_char(completed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS completed_at")
        .bind(id)
        .bind(worker)
        .bind(lease_seconds)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(job_from_row).transpose()
    }

    /// Claims the next pending or lease-expired privacy job for a worker.
    pub async fn claim_next_privacy_job(
        &self,
        worker: &str,
        lease_seconds: i64,
    ) -> Result<Option<PrivacyJobRecord>, StoreError> {
        if lease_seconds <= 0 {
            return Err(StoreError::Validation(
                "privacy lease must be positive".into(),
            ));
        }
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE privacy_jobs SET status = 'failed', error = COALESCE(error, 'privacy job lease expired'), lease_owner = NULL, lease_expires_at = NULL, updated_at = now() WHERE status = 'running' AND lease_expires_at <= now() AND attempts >= 5",
        )
        .execute(&mut *tx)
        .await?;
        let row = sqlx::query(
            "WITH next AS (SELECT id FROM privacy_jobs WHERE status = 'pending' OR (status = 'running' AND lease_expires_at <= now() AND attempts < 5) ORDER BY created_at, id FOR UPDATE SKIP LOCKED LIMIT 1) UPDATE privacy_jobs p SET status = 'running', attempts = attempts + 1, lease_owner = $1, lease_expires_at = now() + ($2 * interval '1 second'), updated_at = now() FROM next WHERE p.id = next.id RETURNING p.id, p.tenant_id, p.app_id, p.kind, p.user_ref, p.target_user_id, p.status, p.attempts, p.result, p.error, to_char(p.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS created_at, to_char(p.updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS updated_at, to_char(p.completed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS completed_at",
        )
        .bind(worker)
        .bind(lease_seconds)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        row.as_ref().map(job_from_row).transpose()
    }

    /// Marks a privacy job completed with its result.
    pub async fn complete_privacy_job(
        &self,
        id: Uuid,
        result: &Value,
        clear_user_ref: bool,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "UPDATE privacy_jobs SET status = 'completed', result = $2, error = NULL, lease_owner = NULL, lease_expires_at = NULL, completed_at = now(), updated_at = now(), user_ref = CASE WHEN $3 THEN NULL ELSE user_ref END WHERE id = $1",
        )
        .bind(id)
        .bind(result)
        .bind(clear_user_ref)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Marks a privacy job failed with a content-free error string.
    pub async fn fail_privacy_job(&self, id: Uuid, error: &str) -> Result<(), StoreError> {
        let error: String = error.chars().take(1000).collect();
        sqlx::query(
            "UPDATE privacy_jobs SET status = 'failed', error = $2, lease_owner = NULL, lease_expires_at = NULL, updated_at = now() WHERE id = $1 AND status = 'running'",
        )
        .bind(id)
        .bind(error)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Requeues a failed privacy job owned by the caller's app.
    pub async fn retry_privacy_job(
        &self,
        owner: ResourceOwner,
        id: Uuid,
    ) -> Result<Option<PrivacyJobRecord>, StoreError> {
        let row = sqlx::query("UPDATE privacy_jobs SET status = 'pending', error = NULL, lease_owner = NULL, lease_expires_at = NULL, updated_at = now() WHERE id = $1 AND tenant_id = $2 AND app_id = $3 AND status = 'failed' RETURNING id, tenant_id, app_id, kind, user_ref, target_user_id, status, attempts, result, error, to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS created_at, to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS updated_at, to_char(completed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS completed_at")
        .bind(id)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(job_from_row).transpose()
    }

    /// Clears completed export archives older than `retention`.
    pub async fn prune_privacy_exports(&self, retention: Duration) -> Result<u64, StoreError> {
        if retention.is_zero() {
            return Ok(0);
        }
        let seconds = i64::try_from(retention.as_secs()).unwrap_or(i64::MAX);
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "DELETE FROM privacy_audio_links WHERE job_id IN (SELECT id FROM privacy_jobs WHERE kind = 'export' AND status = 'completed' AND completed_at < now() - ($1 * interval '1 second'))",
        )
        .bind(seconds)
        .execute(&mut *tx)
        .await?;
        let result = sqlx::query(
            "UPDATE privacy_jobs SET result = NULL, user_ref = NULL, updated_at = now() WHERE kind = 'export' AND status = 'completed' AND result IS NOT NULL AND completed_at < now() - ($1 * interval '1 second')",
        )
        .bind(seconds)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(result.rows_affected())
    }

    /// Deletes expired short-lived export audio links.
    pub async fn prune_privacy_audio_links(&self) -> Result<u64, StoreError> {
        let result = sqlx::query("DELETE FROM privacy_audio_links WHERE expires_at <= now()")
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected())
    }

    /// Resolves an unexpired privacy export audio link token.
    pub async fn resolve_privacy_audio_link(
        &self,
        token: &str,
    ) -> Result<Option<PrivacyAudioLinkRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT tenant_id, app_id, job_id, audio_id FROM privacy_audio_links WHERE token_hash = $1 AND expires_at > now()",
        )
        .bind(privacy_link_hash(token))
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(PrivacyAudioLinkRecord {
            tenant_id: TenantId(row.try_get("tenant_id")?),
            app_id: AppId(row.try_get("app_id")?),
            job_id: row.try_get("job_id")?,
            audio_id: AudioObjectId(row.try_get("audio_id")?),
        }))
    }

    async fn insert_privacy_audio_link_tx(
        tx: &mut Transaction<'_, Postgres>,
        job: &PrivacyJobRecord,
        audio_id: AudioObjectId,
        ttl_seconds: i64,
    ) -> Result<String, StoreError> {
        let token = new_link_token();
        sqlx::query(
            "INSERT INTO privacy_audio_links (token_hash, tenant_id, app_id, job_id, audio_id, expires_at) VALUES ($1, $2, $3, $4, $5, now() + ($6 * interval '1 second'))",
        )
        .bind(privacy_link_hash(&token))
        .bind(job.tenant_id.0)
        .bind(job.app_id.0)
        .bind(job.id)
        .bind(audio_id.0)
        .bind(ttl_seconds)
        .execute(&mut **tx)
        .await?;
        Ok(token)
    }

    async fn export_audio_json_tx(
        tx: &mut Transaction<'_, Postgres>,
        job: &PrivacyJobRecord,
        audio: &AudioObject,
        ttl_seconds: i64,
    ) -> Result<Value, StoreError> {
        let status: Option<String> = sqlx::query_scalar(
            "SELECT status FROM storage_objects WHERE destination = $1 AND object_key = $2 AND kind = 'audio' ORDER BY created_at DESC LIMIT 1",
        )
        .bind(&audio.destination)
        .bind(&audio.object_key)
        .fetch_optional(&mut **tx)
        .await?;
        let available = status.as_deref() != Some("deleted");
        let mut value = json!({
            "audio_id": audio.id.0,
            "media_type": audio.media_type,
            "size_bytes": audio.size_bytes,
            "available": available,
        });
        if available {
            let token = Self::insert_privacy_audio_link_tx(tx, job, audio.id, ttl_seconds).await?;
            value["url"] = json!(format!("/v1/privacy/audio/{token}"));
        }
        Ok(value)
    }

    /// Builds the user's content export archive and creates short-lived audio links.
    ///
    /// Usage and cost records are intentionally excluded.
    pub async fn build_user_export(
        &self,
        job: &PrivacyJobRecord,
        user_ref: &str,
        link_ttl_seconds: i64,
    ) -> Result<Value, StoreError> {
        if link_ttl_seconds <= 0 {
            return Err(StoreError::Validation(
                "privacy audio link ttl must be positive".into(),
            ));
        }
        let owner = ResourceOwner {
            tenant_id: job.tenant_id,
            app_id: job.app_id,
        };
        let mut tx = self.pool.begin().await?;

        let recordings_rows = sqlx::query(
            "SELECT r.id, r.session_id, r.source, r.title, r.expected_size_bytes, r.checksum_sha256, to_char(r.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS created_at, to_char(r.updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS updated_at FROM recordings r JOIN sessions s ON s.id = r.session_id WHERE r.tenant_id = $1 AND r.app_id = $2 AND s.user_ref = $3 ORDER BY r.created_at, r.id",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .fetch_all(&mut *tx)
        .await?;

        let mut recordings = Vec::with_capacity(recordings_rows.len());
        for row in recordings_rows {
            let recording_id: Uuid = row.try_get("id")?;
            let session_id: Uuid = row.try_get("session_id")?;
            let transcript_rows = sqlx::query(
                "SELECT t.id, t.job_id, t.status, t.stream_id, t.channel_index, t.content, t.processed_samples, to_char(t.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at, to_char(t.updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS updated_at FROM transcripts t WHERE t.tenant_id = $1 AND t.app_id = $2 AND (t.session_id = $3 OR t.job_id IN (SELECT j.id FROM jobs j WHERE j.session_id = $3 AND j.tenant_id = $1 AND j.app_id = $2)) ORDER BY t.created_at, t.id",
            )
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .bind(session_id)
            .fetch_all(&mut *tx)
            .await?;
            let transcripts = transcript_rows
                .into_iter()
                .map(|row| {
                    Ok(json!({
                        "id": row.try_get::<Uuid, _>("id")?,
                        "job_id": row.try_get::<Option<Uuid>, _>("job_id")?,
                        "status": row.try_get::<String, _>("status")?,
                        "stream_id": row.try_get::<Option<i32>, _>("stream_id")?,
                        "channel_index": row.try_get::<Option<i32>, _>("channel_index")?,
                        "content": row.try_get::<Value, _>("content")?,
                        "processed_samples": row.try_get::<Option<i64>, _>("processed_samples")?,
                        "created_at": row.try_get::<String, _>("created_at")?,
                        "updated_at": row.try_get::<String, _>("updated_at")?,
                    }))
                })
                .collect::<Result<Vec<_>, StoreError>>()?;

            let event_rows = sqlx::query(
                "SELECT id, event_type, payload, to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at FROM recording_events WHERE recording_id = $1 AND tenant_id = $2 AND app_id = $3 ORDER BY id",
            )
            .bind(recording_id)
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_all(&mut *tx)
            .await?;
            let events = event_rows
                .into_iter()
                .map(|row| {
                    Ok(json!({
                        "id": row.try_get::<i64, _>("id")?,
                        "event_type": row.try_get::<String, _>("event_type")?,
                        "payload": row.try_get::<Value, _>("payload")?,
                        "created_at": row.try_get::<String, _>("created_at")?,
                    }))
                })
                .collect::<Result<Vec<_>, StoreError>>()?;

            let audio_rows = sqlx::query(
                "SELECT DISTINCT a.id, a.destination, a.object_key, a.media_type, a.size_bytes FROM audio_objects a WHERE a.tenant_id = $1 AND a.app_id = $2 AND (a.session_id = $3 OR a.id IN (SELECT j.audio_id FROM jobs j WHERE j.session_id = $3 AND j.tenant_id = $1 AND j.app_id = $2 AND j.audio_id IS NOT NULL)) ORDER BY a.id",
            )
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .bind(session_id)
            .fetch_all(&mut *tx)
            .await?;
            let mut audio = Vec::with_capacity(audio_rows.len());
            for audio_row in audio_rows {
                let object = AudioObject {
                    id: AudioObjectId(audio_row.try_get("id")?),
                    destination: audio_row.try_get("destination")?,
                    object_key: audio_row.try_get("object_key")?,
                    media_type: audio_row.try_get("media_type")?,
                    size_bytes: audio_row.try_get("size_bytes")?,
                };
                audio.push(
                    Self::export_audio_json_tx(&mut tx, job, &object, link_ttl_seconds).await?,
                );
            }

            recordings.push(json!({
                "id": recording_id,
                "session_id": session_id,
                "source": row.try_get::<String, _>("source")?,
                "title": row.try_get::<Option<String>, _>("title")?,
                "expected_size_bytes": row.try_get::<Option<i64>, _>("expected_size_bytes")?,
                "checksum_sha256": row.try_get::<Option<String>, _>("checksum_sha256")?,
                "created_at": row.try_get::<String, _>("created_at")?,
                "updated_at": row.try_get::<String, _>("updated_at")?,
                "transcripts": transcripts,
                "events": events,
                "audio": audio,
            }));
        }

        let conversation_rows = sqlx::query(
            "SELECT c.id, c.session_id, c.state, c.config, to_char(c.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at, to_char(c.stopped_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS stopped_at FROM conversations c JOIN sessions s ON s.id = c.session_id WHERE c.tenant_id = $1 AND c.app_id = $2 AND s.user_ref = $3 ORDER BY c.created_at, c.id",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .fetch_all(&mut *tx)
        .await?;
        let mut conversations = Vec::with_capacity(conversation_rows.len());
        for row in conversation_rows {
            let conversation_id: Uuid = row.try_get("id")?;
            let turn_rows = sqlx::query(
                "SELECT id, user_text, assistant_text, to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at FROM conversation_turns WHERE conversation_id = $1 AND tenant_id = $2 AND app_id = $3 ORDER BY created_at, id",
            )
            .bind(conversation_id)
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_all(&mut *tx)
            .await?;
            let turns = turn_rows
                .into_iter()
                .map(|row| {
                    Ok(json!({
                        "id": row.try_get::<Uuid, _>("id")?,
                        "user_text": row.try_get::<String, _>("user_text")?,
                        "assistant_text": row.try_get::<String, _>("assistant_text")?,
                        "created_at": row.try_get::<String, _>("created_at")?,
                    }))
                })
                .collect::<Result<Vec<_>, StoreError>>()?;
            conversations.push(json!({
                "id": conversation_id,
                "session_id": row.try_get::<Uuid, _>("session_id")?,
                "state": row.try_get::<String, _>("state")?,
                "config": row.try_get::<Value, _>("config")?,
                "created_at": row.try_get::<String, _>("created_at")?,
                "stopped_at": row.try_get::<Option<String>, _>("stopped_at")?,
                "turns": turns,
            }));
        }

        let speech_rows = sqlx::query(
            "SELECT id, cancelled, to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at FROM tts_requests WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3 ORDER BY created_at, id",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .fetch_all(&mut *tx)
        .await?;
        let speech_requests = speech_rows
            .into_iter()
            .map(|row| {
                Ok(json!({
                    "id": row.try_get::<Uuid, _>("id")?,
                    "cancelled": row.try_get::<bool, _>("cancelled")?,
                    "created_at": row.try_get::<String, _>("created_at")?,
                }))
            })
            .collect::<Result<Vec<_>, StoreError>>()?;

        let speaker_rows = sqlx::query(
            "SELECT id, external_id, display_name, candidate_names, to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at FROM speakers WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3 ORDER BY created_at, id",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .fetch_all(&mut *tx)
        .await?;
        let mut speakers = Vec::with_capacity(speaker_rows.len());
        for row in speaker_rows {
            let speaker_id: Uuid = row.try_get("id")?;
            let sample_rows = sqlx::query(
                "SELECT sm.id, sm.embedding, sm.embedding_model, to_char(sm.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at, a.id AS audio_id, a.destination, a.object_key, a.media_type, a.size_bytes FROM speaker_samples sm JOIN audio_objects a ON a.id = sm.audio_id WHERE sm.speaker_id = $1 AND sm.tenant_id = $2 AND sm.app_id = $3 ORDER BY sm.created_at, sm.id",
            )
            .bind(speaker_id)
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_all(&mut *tx)
            .await?;
            let mut samples = Vec::with_capacity(sample_rows.len());
            for sample in sample_rows {
                let object = AudioObject {
                    id: AudioObjectId(sample.try_get("audio_id")?),
                    destination: sample.try_get("destination")?,
                    object_key: sample.try_get("object_key")?,
                    media_type: sample.try_get("media_type")?,
                    size_bytes: sample.try_get("size_bytes")?,
                };
                let audio =
                    Self::export_audio_json_tx(&mut tx, job, &object, link_ttl_seconds).await?;
                let embedding: Vec<f64> = sample.try_get("embedding")?;
                samples.push(json!({
                    "id": sample.try_get::<Uuid, _>("id")?,
                    "audio_id": object.id.0,
                    "embedding": embedding,
                    "embedding_model": sample.try_get::<String, _>("embedding_model")?,
                    "created_at": sample.try_get::<String, _>("created_at")?,
                    "audio": audio,
                }));
            }
            speakers.push(json!({
                "id": speaker_id,
                "external_id": row.try_get::<String, _>("external_id")?,
                "display_name": row.try_get::<Option<String>, _>("display_name")?,
                "candidate_names": row.try_get::<Vec<String>, _>("candidate_names")?,
                "created_at": row.try_get::<String, _>("created_at")?,
                "samples": samples,
            }));
        }

        let transcript_rows = sqlx::query(
            "SELECT t.id, t.session_id, t.job_id, t.status, t.stream_id, t.channel_index, t.content, to_char(t.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at FROM transcripts t WHERE t.tenant_id = $1 AND t.app_id = $2 AND (t.session_id IN (SELECT id FROM sessions WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3) OR t.job_id IN (SELECT id FROM jobs WHERE tenant_id = $1 AND app_id = $2 AND (user_ref = $3 OR session_id IN (SELECT id FROM sessions WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3)))) ORDER BY t.created_at, t.id",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .fetch_all(&mut *tx)
        .await?;
        let transcripts = transcript_rows
            .into_iter()
            .map(|row| {
                Ok(json!({
                    "id": row.try_get::<Uuid, _>("id")?,
                    "session_id": row.try_get::<Option<Uuid>, _>("session_id")?,
                    "job_id": row.try_get::<Option<Uuid>, _>("job_id")?,
                    "status": row.try_get::<String, _>("status")?,
                    "stream_id": row.try_get::<Option<i32>, _>("stream_id")?,
                    "channel_index": row.try_get::<Option<i32>, _>("channel_index")?,
                    "content": row.try_get::<Value, _>("content")?,
                    "created_at": row.try_get::<String, _>("created_at")?,
                }))
            })
            .collect::<Result<Vec<_>, StoreError>>()?;

        let generated_at: String = sqlx::query_scalar(
            "SELECT to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
        )
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(json!({
            "version": 1,
            "generated_at": generated_at,
            "recordings": recordings,
            "transcripts": transcripts,
            "conversations": conversations,
            "speech_requests": speech_requests,
            "speakers": speakers,
        }))
    }

    /// Cancels active work for one app user and returns storage objects to delete.
    pub async fn begin_user_deletion(
        &self,
        owner: ResourceOwner,
        user_ref: &str,
    ) -> Result<UserDeletionPlan, StoreError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE sessions SET status = 'closed', closed_at = COALESCE(closed_at, now()) WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3 AND status = 'open'",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE work_items SET status = 'failed', lease_owner = NULL, lease_expires_at = NULL, last_error = 'user deletion', updated_at = now() WHERE status IN ('pending', 'leased') AND job_id IN (SELECT j.id FROM jobs j WHERE j.tenant_id = $1 AND j.app_id = $2 AND (j.user_ref = $3 OR j.session_id IN (SELECT id FROM sessions WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3)))",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE jobs SET status = 'failed', updated_at = now() WHERE tenant_id = $1 AND app_id = $2 AND status IN ('queued', 'running') AND (user_ref = $3 OR session_id IN (SELECT id FROM sessions WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3))",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .execute(&mut *tx)
        .await?;
        let tts_ids: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE tts_requests SET cancelled = true WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3 AND NOT cancelled RETURNING id",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .fetch_all(&mut *tx)
        .await?;
        for id in tts_ids {
            sqlx::query("SELECT pg_notify('tts_cancel', $1)")
                .bind(id.to_string())
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query(
            "DELETE FROM recording_reconnect_tokens WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM live_tickets WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM resource_grants WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .execute(&mut *tx)
        .await?;

        let storage_rows = sqlx::query(
            "SELECT id, object_id, tenant_id, app_id, user_ref, session_id, recording_id, destination, object_key, kind, size_bytes, status, to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS created_at, to_char(last_seen_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS last_seen_at, to_char(last_metered_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS last_metered_at, to_char(deleted_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS deleted_at, deletion_source, to_char(lifecycle_expected_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS lifecycle_expected_at FROM storage_objects so WHERE so.tenant_id = $1 AND so.app_id = $2 AND so.status = 'active' AND (so.user_ref = $3 OR so.session_id IN (SELECT id FROM sessions WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3) OR so.recording_id IN (SELECT r.id FROM recordings r JOIN sessions s ON s.id = r.session_id WHERE r.tenant_id = $1 AND r.app_id = $2 AND s.user_ref = $3) OR so.object_id IN (SELECT a.id FROM audio_objects a WHERE a.tenant_id = $1 AND a.app_id = $2 AND (a.user_ref = $3 OR a.session_id IN (SELECT id FROM sessions WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3))) OR so.object_key IN (SELECT c.object_key FROM session_chunks c WHERE c.tenant_id = $1 AND c.app_id = $2 AND c.session_id IN (SELECT id FROM sessions WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3))) ORDER BY created_at, id",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .fetch_all(&mut *tx)
        .await?;
        let storage = storage_rows
            .iter()
            .map(crate::storage::storage_object_from_row)
            .collect::<Result<Vec<_>, _>>()?;
        let multipart_rows = sqlx::query(
            "SELECT id, tenant_id, app_id, user_ref, session_id, recording_id, destination, object_key, upload_id, size_bytes, status, to_char(last_activity_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS last_activity_at, to_char(last_metered_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS last_metered_at FROM storage_multipart_uploads WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3 AND status = 'active' ORDER BY started_at, id",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .fetch_all(&mut *tx)
        .await?;
        let multipart = multipart_rows
            .iter()
            .map(crate::storage::multipart_from_row)
            .collect::<Result<Vec<_>, _>>()?;
        tx.commit().await?;
        Ok(UserDeletionPlan { storage, multipart })
    }

    /// Removes all user content, grants, quotas, and the app user mapping from
    /// Postgres after the storage bytes have been removed. Usage, cost, and audit
    /// records are retained under the internal user id.
    pub async fn finish_user_deletion(
        &self,
        owner: ResourceOwner,
        user_ref: &str,
    ) -> Result<Value, StoreError> {
        let mut tx = self.pool.begin().await?;
        let remaining: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM storage_objects so WHERE so.tenant_id = $1 AND so.app_id = $2 AND so.status = 'active' AND (so.user_ref = $3 OR so.session_id IN (SELECT id FROM sessions WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3) OR so.recording_id IN (SELECT r.id FROM recordings r JOIN sessions s ON s.id = r.session_id WHERE r.tenant_id = $1 AND r.app_id = $2 AND s.user_ref = $3) OR so.object_id IN (SELECT a.id FROM audio_objects a WHERE a.tenant_id = $1 AND a.app_id = $2 AND (a.user_ref = $3 OR a.session_id IN (SELECT id FROM sessions WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3))) OR so.object_key IN (SELECT c.object_key FROM session_chunks c WHERE c.tenant_id = $1 AND c.app_id = $2 AND c.session_id IN (SELECT id FROM sessions WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3)))",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .fetch_one(&mut *tx)
        .await?;
        if remaining > 0 {
            return Err(StoreError::Conflict(
                "user storage changed during deletion; retry".into(),
            ));
        }
        let tenant = owner.tenant_id.0;
        let app = owner.app_id.0;
        let user_scope = format!("{app}:{user_ref}");
        let mut removed = 0_u64;
        let statements: &[(&str, bool)] = &[
            (
                "DELETE FROM recording_reconnect_tokens WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3",
                false,
            ),
            (
                "DELETE FROM live_tickets WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3",
                false,
            ),
            (
                "DELETE FROM resource_grants WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3",
                false,
            ),
            (
                "DELETE FROM processing_stage_results WHERE tenant_id = $1 AND app_id = $2 AND job_id IN (SELECT id FROM jobs WHERE tenant_id = $1 AND app_id = $2 AND (user_ref = $3 OR session_id IN (SELECT id FROM sessions WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3)))",
                true,
            ),
            (
                "DELETE FROM transcripts WHERE tenant_id = $1 AND app_id = $2 AND (session_id IN (SELECT id FROM sessions WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3) OR job_id IN (SELECT id FROM jobs WHERE tenant_id = $1 AND app_id = $2 AND (user_ref = $3 OR session_id IN (SELECT id FROM sessions WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3))))",
                true,
            ),
            (
                "DELETE FROM session_jobs WHERE tenant_id = $1 AND app_id = $2 AND (session_id IN (SELECT id FROM sessions WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3) OR job_id IN (SELECT id FROM jobs WHERE tenant_id = $1 AND app_id = $2 AND (user_ref = $3 OR session_id IN (SELECT id FROM sessions WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3))))",
                true,
            ),
            (
                "DELETE FROM correction_windows WHERE tenant_id = $1 AND app_id = $2 AND session_id IN (SELECT id FROM sessions WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3)",
                true,
            ),
            (
                "DELETE FROM recordings WHERE tenant_id = $1 AND app_id = $2 AND session_id IN (SELECT id FROM sessions WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3)",
                true,
            ),
            (
                "DELETE FROM conversation_turns WHERE tenant_id = $1 AND app_id = $2 AND conversation_id IN (SELECT c.id FROM conversations c JOIN sessions s ON s.id = c.session_id WHERE c.tenant_id = $1 AND c.app_id = $2 AND s.user_ref = $3)",
                true,
            ),
            (
                "DELETE FROM conversations WHERE tenant_id = $1 AND app_id = $2 AND session_id IN (SELECT id FROM sessions WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3)",
                true,
            ),
            (
                "DELETE FROM tts_requests WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3",
                true,
            ),
            (
                "DELETE FROM jobs WHERE tenant_id = $1 AND app_id = $2 AND (user_ref = $3 OR session_id IN (SELECT id FROM sessions WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3))",
                true,
            ),
        ];
        for (statement, count) in statements {
            let result = sqlx::query(*statement)
                .bind(tenant)
                .bind(app)
                .bind(user_ref)
                .execute(&mut *tx)
                .await?;
            if *count {
                removed += result.rows_affected();
            }
        }
        let result = sqlx::query(
            "WITH deleted_samples AS (DELETE FROM speaker_samples WHERE tenant_id = $1 AND app_id = $2 AND speaker_id IN (SELECT id FROM speakers WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3) RETURNING audio_id) DELETE FROM audio_objects a WHERE a.tenant_id = $1 AND a.app_id = $2 AND (a.id IN (SELECT audio_id FROM deleted_samples) OR a.user_ref = $3 OR a.session_id IN (SELECT id FROM sessions WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3))",
        )
        .bind(tenant)
        .bind(app)
        .bind(user_ref)
        .execute(&mut *tx)
        .await?;
        removed += result.rows_affected();
        let result = sqlx::query(
            "DELETE FROM speakers WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3",
        )
        .bind(tenant)
        .bind(app)
        .bind(user_ref)
        .execute(&mut *tx)
        .await?;
        removed += result.rows_affected();
        let result = sqlx::query(
            "DELETE FROM sessions WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3",
        )
        .bind(tenant)
        .bind(app)
        .bind(user_ref)
        .execute(&mut *tx)
        .await?;
        removed += result.rows_affected();

        sqlx::query(
            "UPDATE quota_usage u SET reserved = GREATEST(u.reserved - i.amount, 0) FROM quota_reservation_items i WHERE i.reservation_id IN (SELECT id FROM quota_reservations WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3 AND state = 'reserved') AND u.tenant_id = $1 AND u.scope_kind = i.scope_kind AND u.scope_id = i.scope_id AND u.dimension = i.dimension AND u.window_start = i.window_start",
        )
        .bind(tenant)
        .bind(app)
        .bind(user_ref)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM quota_reservations WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3",
        )
        .bind(tenant)
        .bind(app)
        .bind(user_ref)
        .execute(&mut *tx)
        .await?;
        for statement in [
            "DELETE FROM quota_policies WHERE tenant_id = $1 AND scope_kind = 'user' AND scope_id = $2",
            "DELETE FROM quota_usage WHERE tenant_id = $1 AND scope_kind = 'user' AND scope_id = $2",
            "DELETE FROM rate_limit_counters WHERE tenant_id = $1 AND scope_kind = 'user' AND scope_id = $2",
        ] {
            sqlx::query(statement)
                .bind(tenant)
                .bind(&user_scope)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query(
            "DELETE FROM privacy_audio_links WHERE job_id IN (SELECT id FROM privacy_jobs WHERE tenant_id = $1 AND app_id = $2 AND kind = 'export' AND user_ref = $3)",
        )
        .bind(tenant)
        .bind(app)
        .bind(user_ref)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE privacy_jobs SET result = NULL, user_ref = NULL, updated_at = now() WHERE tenant_id = $1 AND app_id = $2 AND kind = 'export' AND user_ref = $3",
        )
        .bind(tenant)
        .bind(app)
        .bind(user_ref)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE storage_objects SET user_ref = NULL WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3",
        )
        .bind(tenant)
        .bind(app)
        .bind(user_ref)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE storage_multipart_uploads SET user_ref = NULL WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3",
        )
        .bind(tenant)
        .bind(app)
        .bind(user_ref)
        .execute(&mut *tx)
        .await?;
        let mapping_removed = sqlx::query(
            "DELETE FROM principals WHERE tenant_id = $1 AND app_id = $2 AND kind = 'user' AND external_ref = $3",
        )
        .bind(tenant)
        .bind(app)
        .bind(user_ref)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(json!({
            "deleted_content_rows": removed,
            "user_mapping_removed": mapping_removed > 0,
        }))
    }

    /// Deletes stopped conversations older than `retention` that have no active jobs.
    pub async fn prune_conversations(
        &self,
        retention: Duration,
        tenant_id: Option<TenantId>,
    ) -> Result<PrunedObjects, StoreError> {
        if retention.is_zero() {
            return Ok(PrunedObjects::default());
        }
        let retention_ms = i64::try_from(retention.as_millis())
            .map_err(|_| StoreError::Validation("retention is too long".into()))?;
        let mut tx = self.pool.begin().await?;
        let rows = sqlx::query(
            "SELECT c.id, c.session_id FROM conversations c JOIN sessions s ON s.id = c.session_id WHERE c.state = 'stopped' AND COALESCE(c.stopped_at, c.created_at) < now() - ($1 * interval '1 millisecond') AND ($2::uuid IS NULL OR c.tenant_id = $2) AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.session_id = c.session_id AND j.status IN ('queued', 'running')) FOR UPDATE OF c",
        )
        .bind(retention_ms)
        .bind(tenant_id.map(|id| id.0))
        .fetch_all(&mut *tx)
        .await?;
        let mut objects = PrunedObjects::default();
        for row in rows {
            let conversation_id: Uuid = row.try_get("id")?;
            let session_id: Uuid = row.try_get("session_id")?;
            let deletion =
                delete_session_content_in_tx(&mut tx, session_id, Some(conversation_id)).await?;
            objects.audio.extend(deletion.audio);
            objects.chunk_keys.extend(deletion.chunk_keys);
        }
        tx.commit().await?;
        Ok(objects)
    }

    /// Deletes speech request rows older than `retention`, cancelling active streams.
    pub async fn prune_speech_requests(
        &self,
        retention: Duration,
        tenant_id: Option<TenantId>,
    ) -> Result<u64, StoreError> {
        if retention.is_zero() {
            return Ok(0);
        }
        let retention_ms = i64::try_from(retention.as_millis())
            .map_err(|_| StoreError::Validation("retention is too long".into()))?;
        let mut tx = self.pool.begin().await?;
        let rows = sqlx::query(
            "DELETE FROM tts_requests WHERE created_at < now() - ($1 * interval '1 millisecond') AND ($2::uuid IS NULL OR tenant_id = $2) RETURNING id",
        )
        .bind(retention_ms)
        .bind(tenant_id.map(|id| id.0))
        .fetch_all(&mut *tx)
        .await?;
        for row in &rows {
            let id: Uuid = row.try_get("id")?;
            sqlx::query("SELECT pg_notify('tts_cancel', $1)")
                .bind(id.to_string())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(u64::try_from(rows.len()).unwrap_or(u64::MAX))
    }

    /// Deletes speaker samples older than `retention`, then empty old speakers.
    pub async fn prune_speakers(
        &self,
        retention: Duration,
        tenant_id: Option<TenantId>,
    ) -> Result<PrunedObjects, StoreError> {
        if retention.is_zero() {
            return Ok(PrunedObjects::default());
        }
        let retention_ms = i64::try_from(retention.as_millis())
            .map_err(|_| StoreError::Validation("retention is too long".into()))?;
        let mut tx = self.pool.begin().await?;
        let rows = sqlx::query(
            "WITH deleted_samples AS (DELETE FROM speaker_samples sm WHERE sm.created_at < now() - ($1 * interval '1 millisecond') AND ($2::uuid IS NULL OR sm.tenant_id = $2) RETURNING sm.audio_id) DELETE FROM audio_objects a WHERE a.id IN (SELECT audio_id FROM deleted_samples) AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.audio_id = a.id) RETURNING a.id, a.destination, a.object_key, a.media_type, a.size_bytes",
        )
        .bind(retention_ms)
        .bind(tenant_id.map(|id| id.0))
        .fetch_all(&mut *tx)
        .await?;
        let mut objects = PrunedObjects::default();
        for row in rows {
            objects.audio.push(AudioObject {
                id: AudioObjectId(row.try_get("id")?),
                destination: row.try_get("destination")?,
                object_key: row.try_get("object_key")?,
                media_type: row.try_get("media_type")?,
                size_bytes: row.try_get("size_bytes")?,
            });
        }
        sqlx::query(
            "DELETE FROM speakers sp WHERE sp.created_at < now() - ($1 * interval '1 millisecond') AND ($2::uuid IS NULL OR sp.tenant_id = $2) AND NOT EXISTS (SELECT 1 FROM speaker_samples sm WHERE sm.speaker_id = sp.id)",
        )
        .bind(retention_ms)
        .bind(tenant_id.map(|id| id.0))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(objects)
    }

    /// Deletes recordings (and their sessions/jobs) older than `retention` that
    /// have no active jobs or sessions, including recordings without jobs.
    pub async fn prune_recordings(
        &self,
        retention: Duration,
        tenant_id: Option<TenantId>,
    ) -> Result<PrunedObjects, StoreError> {
        if retention.is_zero() {
            return Ok(PrunedObjects::default());
        }
        let retention_ms = i64::try_from(retention.as_millis())
            .map_err(|_| StoreError::Validation("retention is too long".into()))?;
        let mut tx = self.pool.begin().await?;
        let rows = sqlx::query(
            "SELECT r.id FROM recordings r JOIN sessions s ON s.id = r.session_id WHERE r.created_at < now() - ($1 * interval '1 millisecond') AND ($2::uuid IS NULL OR r.tenant_id = $2) AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.session_id = r.session_id AND j.status IN ('queued', 'running')) AND s.status = 'closed' ORDER BY r.created_at, r.id FOR UPDATE OF r",
        )
        .bind(retention_ms)
        .bind(tenant_id.map(|id| id.0))
        .fetch_all(&mut *tx)
        .await?;
        let mut objects = PrunedObjects::default();
        for row in rows {
            let recording_id = sap_domain::RecordingId(row.try_get("id")?);
            if let Some((deletion, _)) =
                crate::recordings::delete_recording_in_tx(&mut tx, None, recording_id).await?
            {
                objects.audio.extend(deletion.audio);
                objects.chunk_keys.extend(deletion.chunk_keys);
            }
        }
        tx.commit().await?;
        Ok(objects)
    }
}

async fn delete_session_content_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    session_id: Uuid,
    conversation_id: Option<Uuid>,
) -> Result<crate::RecordingDeletion, StoreError> {
    let destination: Option<String> =
        sqlx::query_scalar("SELECT destination FROM sessions WHERE id = $1")
            .bind(session_id)
            .fetch_optional(&mut **tx)
            .await?;
    let Some(destination) = destination else {
        return Ok(crate::RecordingDeletion::default());
    };
    if let Some(conversation_id) = conversation_id {
        sqlx::query("DELETE FROM conversation_turns WHERE conversation_id = $1")
            .bind(conversation_id)
            .execute(&mut **tx)
            .await?;
        sqlx::query("DELETE FROM conversations WHERE id = $1")
            .bind(conversation_id)
            .execute(&mut **tx)
            .await?;
    }
    let chunk_keys: Vec<String> =
        sqlx::query_scalar("DELETE FROM session_chunks WHERE session_id = $1 RETURNING object_key")
            .bind(session_id)
            .fetch_all(&mut **tx)
            .await?;
    let audio_rows = sqlx::query(
        "SELECT DISTINCT a.id, a.destination, a.object_key, a.media_type, a.size_bytes FROM audio_objects a WHERE a.session_id = $1 OR a.id IN (SELECT j.audio_id FROM jobs j WHERE j.session_id = $1 AND j.audio_id IS NOT NULL)",
    )
    .bind(session_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut audio = Vec::with_capacity(audio_rows.len());
    for row in audio_rows {
        audio.push(AudioObject {
            id: AudioObjectId(row.try_get("id")?),
            destination: row.try_get("destination")?,
            object_key: row.try_get("object_key")?,
            media_type: row.try_get("media_type")?,
            size_bytes: row.try_get("size_bytes")?,
        });
    }
    sqlx::query(
        "DELETE FROM transcripts WHERE session_id = $1 OR job_id IN (SELECT id FROM jobs WHERE session_id = $1)",
    )
    .bind(session_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM jobs WHERE session_id = $1")
        .bind(session_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM session_jobs WHERE session_id = $1")
        .bind(session_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "DELETE FROM audio_objects a WHERE a.session_id = $1 AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.audio_id = a.id) AND NOT EXISTS (SELECT 1 FROM speaker_samples s WHERE s.audio_id = a.id)",
    )
    .bind(session_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM sessions WHERE id = $1")
        .bind(session_id)
        .execute(&mut **tx)
        .await?;
    Ok(crate::RecordingDeletion {
        audio,
        chunk_keys: chunk_keys
            .into_iter()
            .map(|key| (destination.clone(), key))
            .collect(),
    })
}
