//! Recording identity, listing, deletion, and durable event queries.

use super::{Claim, SessionChunk, Store, StoreError};
use sap_domain::{
    AudioObject, AudioObjectId, DraftAnnotation, JobId, QUEUE_LIVE_FINAL, QUEUE_RECORDINGS,
    RecordingId, RecordingSource, ResourceOwner, SessionId, TrackRef, TrackRelationship,
    Transcript, TranscriptId, WorkId, WorkKind,
};
use serde_json::Value;
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

/// Creates a recording for an owned session inside an existing transaction.
#[allow(clippy::too_many_arguments)]
pub async fn create_recording_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    id: RecordingId,
    session_id: SessionId,
    source: RecordingSource,
    title: Option<&str>,
    expected_size_bytes: Option<i64>,
    checksum_sha256: Option<&str>,
) -> Result<(), StoreError> {
    let owns_session = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM sessions \
         WHERE id = $1 AND tenant_id = $2 AND app_id = $3)",
    )
    .bind(session_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_one(&mut **tx)
    .await?;
    if !owns_session {
        return Err(StoreError::NotFound("session not found".into()));
    }
    sqlx::query(
        "INSERT INTO recordings \
         (id, session_id, source, title, expected_size_bytes, checksum_sha256, \
          tenant_id, app_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(id.0)
    .bind(session_id.0)
    .bind(source.as_str())
    .bind(title)
    .bind(expected_size_bytes)
    .bind(checksum_sha256)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// A recording row without derived session/transcript state.
#[derive(Debug, Clone)]
pub struct RecordingRecord {
    /// Recording identifier.
    pub id: RecordingId,
    /// Internal durable input session.
    pub session_id: SessionId,
    /// Origin of the recording.
    pub source: RecordingSource,
    /// Optional caller-facing title or filename.
    pub title: Option<String>,
    /// Declared total size for an uploaded file.
    pub expected_size_bytes: Option<i64>,
    /// Declared SHA-256 hex digest for an uploaded file.
    pub checksum_sha256: Option<String>,
    /// Creation timestamp in RFC 3339 form.
    pub created_at: String,
}

/// One durable recording event.
#[derive(Debug, Clone)]
pub struct RecordingEventRecord {
    /// Monotonic event cursor.
    pub id: i64,
    /// Event discriminator.
    pub event_type: String,
    /// Event payload.
    pub payload: Value,
}

/// Objects that must be removed from audio stores after a recording is deleted.
#[derive(Debug, Clone, Default)]
pub struct RecordingDeletion {
    /// Retained audio objects.
    pub audio: Vec<AudioObject>,
    /// Staged input chunks by destination.
    pub chunk_keys: Vec<(String, String)>,
}

/// Objects that must be removed from audio stores after deleting a session.
#[derive(Debug, Clone, Default)]
pub struct SessionDeletion {
    /// Audio destination owning the objects.
    pub destination: String,
    /// Staged input chunks and cached derived audio keys.
    pub object_keys: Vec<String>,
}

/// Objects that must be removed from audio stores after retention pruning.
#[derive(Debug, Clone, Default)]
pub struct PrunedObjects {
    /// Retained audio objects.
    pub audio: Vec<AudioObject>,
    /// Staged input chunks by destination.
    pub chunk_keys: Vec<(String, String)>,
}

/// One part of an upload and its contiguous acknowledgement progress.
#[derive(Debug, Clone)]
pub struct UploadPartProgress {
    /// Stream identifier.
    pub stream_id: u16,
    /// Channel identifier.
    pub channel_index: u16,
    /// Number of contiguous chunks starting at sequence zero.
    pub acked_chunks: u64,
    /// Next sequence the client should send.
    pub next_sequence: u64,
    /// Total acknowledged payload bytes.
    pub bytes_acked: i64,
}

impl Store {
    /// Creates a recording linked to an already-created session.
    pub async fn create_recording(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        source: RecordingSource,
        title: Option<&str>,
        expected_size_bytes: Option<i64>,
        checksum_sha256: Option<&str>,
    ) -> Result<RecordingId, StoreError> {
        let id = RecordingId::new();
        let owns_session = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM sessions \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3)",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_one(&self.pool)
        .await?;
        if !owns_session {
            return Err(StoreError::NotFound("session not found".into()));
        }
        sqlx::query(
            "INSERT INTO recordings \
             (id, session_id, source, title, expected_size_bytes, checksum_sha256, \
              tenant_id, app_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(id.0)
        .bind(session_id.0)
        .bind(source.as_str())
        .bind(title)
        .bind(expected_size_bytes)
        .bind(checksum_sha256)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// Returns a recording by identifier.
    pub async fn get_recording(
        &self,
        owner: ResourceOwner,
        id: RecordingId,
    ) -> Result<Option<RecordingRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT id, session_id, source, title, expected_size_bytes, checksum_sha256, \
                    created_at::text AS created_at \
             FROM recordings \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3",
        )
        .bind(id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&self.pool)
        .await?;
        row.map(recording_from_row).transpose()
    }

    /// Returns the recording linked to a session.
    pub async fn get_recording_by_session(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
    ) -> Result<Option<RecordingRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT id, session_id, source, title, expected_size_bytes, checksum_sha256, \
                    created_at::text AS created_at \
             FROM recordings \
             WHERE session_id = $1 AND tenant_id = $2 AND app_id = $3",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&self.pool)
        .await?;
        row.map(recording_from_row).transpose()
    }

    /// Ensures a session has a recording, returning the existing one if present.
    pub async fn ensure_recording(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        source: RecordingSource,
    ) -> Result<RecordingId, StoreError> {
        if let Some(recording) = self.get_recording_by_session(owner, session_id).await? {
            return Ok(recording.id);
        }
        self.create_recording(owner, session_id, source, None, None, None)
            .await
    }

    /// Lists recordings newest first using the previous page's last id as cursor.
    pub async fn list_recordings(
        &self,
        owner: ResourceOwner,
        limit: i64,
        cursor: Option<RecordingId>,
    ) -> Result<Vec<RecordingRecord>, StoreError> {
        let limit = limit.clamp(1, 100);
        let rows = if let Some(cursor) = cursor {
            sqlx::query(
                "SELECT r.id, r.session_id, r.source, r.title, r.expected_size_bytes, \
                        r.checksum_sha256, r.created_at::text AS created_at \
                 FROM recordings r \
                 WHERE r.tenant_id = $3 AND r.app_id = $4 \
                   AND (r.created_at, r.id) < \
                       (SELECT created_at, id FROM recordings \
                        WHERE id = $2 AND tenant_id = $3 AND app_id = $4) \
                 ORDER BY r.created_at DESC, r.id DESC LIMIT $1",
            )
            .bind(limit)
            .bind(cursor.0)
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query(
                "SELECT r.id, r.session_id, r.source, r.title, r.expected_size_bytes, \
                        r.checksum_sha256, r.created_at::text AS created_at \
                 FROM recordings r WHERE r.tenant_id = $2 AND r.app_id = $3 \
                 ORDER BY r.created_at DESC, r.id DESC LIMIT $1",
            )
            .bind(limit)
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_all(&self.pool)
            .await?
        };
        rows.into_iter().map(recording_from_row).collect()
    }

    /// Records a final whole-file checksum for an upload recording.
    pub async fn set_recording_checksum(
        &self,
        owner: ResourceOwner,
        id: RecordingId,
        checksum_sha256: &str,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "UPDATE recordings SET checksum_sha256 = $2, updated_at = now() \
             WHERE id = $1 AND tenant_id = $3 AND app_id = $4",
        )
        .bind(id.0)
        .bind(checksum_sha256)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Schedules a new transcription run for every assembled part of a closed session.
    pub async fn create_session_transcription_jobs(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        policy: &Value,
    ) -> Result<Vec<sap_domain::JobId>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let jobs = create_session_transcription_jobs_tx(&mut tx, owner, session_id, policy).await?;
        tx.commit().await?;
        Ok(jobs)
    }

    /// Appends a durable event to a recording.
    pub async fn append_recording_event(
        &self,
        owner: ResourceOwner,
        recording_id: RecordingId,
        event_type: &str,
        payload: &Value,
    ) -> Result<i64, StoreError> {
        let id = sqlx::query_scalar::<_, i64>(
            "INSERT INTO recording_events \
             (recording_id, event_type, payload, tenant_id, app_id) \
             SELECT id, $2, $3, tenant_id, app_id FROM recordings \
             WHERE id = $1 AND tenant_id = $4 AND app_id = $5 \
             RETURNING id",
        )
        .bind(recording_id.0)
        .bind(event_type)
        .bind(payload)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_one(&self.pool)
        .await?;
        Ok(id)
    }

    /// Appends an event for the recording linked to a session, when one exists.
    pub async fn append_session_recording_event(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        event_type: &str,
        payload: &Value,
    ) -> Result<Option<i64>, StoreError> {
        let recording = self.get_recording_by_session(owner, session_id).await?;
        match recording {
            Some(recording) => self
                .append_recording_event(owner, recording.id, event_type, payload)
                .await
                .map(Some),
            None => Ok(None),
        }
    }

    /// Lists durable events after a cursor.
    pub async fn list_recording_events(
        &self,
        owner: ResourceOwner,
        recording_id: RecordingId,
        after: i64,
        limit: i64,
    ) -> Result<Vec<RecordingEventRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, event_type, payload FROM recording_events \
             WHERE recording_id = $1 AND id > $2 \
               AND tenant_id = $4 AND app_id = $5 \
             ORDER BY id LIMIT $3",
        )
        .bind(recording_id.0)
        .bind(after)
        .bind(limit.clamp(1, 500))
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(RecordingEventRecord {
                    id: row.try_get("id")?,
                    event_type: row.try_get("event_type")?,
                    payload: row.try_get("payload")?,
                })
            })
            .collect()
    }

    /// Returns the latest event cursor for a recording, or zero.
    pub async fn latest_recording_event_id(
        &self,
        owner: ResourceOwner,
        recording_id: RecordingId,
    ) -> Result<i64, StoreError> {
        let id = sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(MAX(id), 0) FROM recording_events \
             WHERE recording_id = $1 AND tenant_id = $2 AND app_id = $3",
        )
        .bind(recording_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_one(&self.pool)
        .await?;
        Ok(id)
    }

    /// Upserts a draft by stable id/revision, or inserts a legacy draft.
    /// Returns false when a stale revision was ignored.
    pub async fn upsert_draft(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        draft: &DraftAnnotation,
    ) -> Result<bool, StoreError> {
        if draft.end_ms < draft.start_ms {
            return Err(StoreError::Validation(
                "draft end_ms precedes start_ms".into(),
            ));
        }
        if draft.text.chars().count() > 4096 {
            return Err(StoreError::Validation(
                "draft text exceeds 4096 characters".into(),
            ));
        }
        let draft_id = draft.draft_id.unwrap_or_else(Uuid::now_v7);
        let revision = i64::try_from(draft.revision.unwrap_or(1))
            .map_err(|_| StoreError::Validation("draft revision is too large".into()))?;
        if revision <= 0 {
            return Err(StoreError::Validation(
                "draft revision must be positive".into(),
            ));
        }
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT status, draft_mode FROM sessions \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3 FOR SHARE",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| StoreError::NotFound("session not found".into()))?;
        let status: String = row.try_get("status")?;
        let mode: String = row.try_get("draft_mode")?;
        if status != "open" {
            return Err(StoreError::Validation("session is closed".into()));
        }
        if mode != "client" {
            return Err(StoreError::Validation(
                "session did not opt into client drafts".into(),
            ));
        }
        let affected = if draft.draft_id.is_some() {
            sqlx::query(
                "INSERT INTO session_drafts \
                 (id, session_id, draft_id, revision, stream_id, channel_index, start_ms, end_ms, \
                  text, tenant_id, app_id) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
                 ON CONFLICT (session_id, draft_id) WHERE draft_id IS NOT NULL \
                 DO UPDATE SET revision = EXCLUDED.revision, stream_id = EXCLUDED.stream_id, \
                     channel_index = EXCLUDED.channel_index, start_ms = EXCLUDED.start_ms, \
                     end_ms = EXCLUDED.end_ms, text = EXCLUDED.text, received_at = now() \
                 WHERE EXCLUDED.revision > session_drafts.revision",
            )
            .bind(Uuid::now_v7())
            .bind(session_id.0)
            .bind(draft_id)
            .bind(revision)
            .bind(i32::from(draft.stream_id))
            .bind(i32::from(draft.channel_index))
            .bind(
                i64::try_from(draft.start_ms)
                    .map_err(|_| StoreError::Validation("start_ms too large".into()))?,
            )
            .bind(
                i64::try_from(draft.end_ms)
                    .map_err(|_| StoreError::Validation("end_ms too large".into()))?,
            )
            .bind(&draft.text)
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .execute(&mut *tx)
            .await?
            .rows_affected()
        } else {
            sqlx::query(
                "INSERT INTO session_drafts \
                 (id, session_id, draft_id, revision, stream_id, channel_index, start_ms, end_ms, \
                  text, tenant_id, app_id) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
            )
            .bind(Uuid::now_v7())
            .bind(session_id.0)
            .bind(draft_id)
            .bind(revision)
            .bind(i32::from(draft.stream_id))
            .bind(i32::from(draft.channel_index))
            .bind(
                i64::try_from(draft.start_ms)
                    .map_err(|_| StoreError::Validation("start_ms too large".into()))?,
            )
            .bind(
                i64::try_from(draft.end_ms)
                    .map_err(|_| StoreError::Validation("end_ms too large".into()))?,
            )
            .bind(&draft.text)
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .execute(&mut *tx)
            .await?
            .rows_affected()
        };
        tx.commit().await?;
        Ok(affected > 0)
    }

    /// Lists current drafts for a session.
    pub async fn list_drafts(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
    ) -> Result<Vec<DraftAnnotation>, StoreError> {
        let rows = sqlx::query(
            "SELECT draft_id, revision, stream_id, channel_index, start_ms, end_ms, text \
             FROM session_drafts \
             WHERE session_id = $1 AND tenant_id = $2 AND app_id = $3 \
             ORDER BY received_at, id",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(DraftAnnotation {
                    draft_id: row.try_get("draft_id")?,
                    revision: Some(
                        u64::try_from(row.try_get::<i64, _>("revision")?).map_err(|_| {
                            StoreError::InvalidData("invalid draft revision".into())
                        })?,
                    ),
                    stream_id: u16::try_from(row.try_get::<i32, _>("stream_id")?)
                        .map_err(|_| StoreError::InvalidData("invalid draft stream".into()))?,
                    channel_index: u16::try_from(row.try_get::<i32, _>("channel_index")?)
                        .map_err(|_| StoreError::InvalidData("invalid draft channel".into()))?,
                    start_ms: u64::try_from(row.try_get::<i64, _>("start_ms")?)
                        .map_err(|_| StoreError::InvalidData("invalid draft start".into()))?,
                    end_ms: u64::try_from(row.try_get::<i64, _>("end_ms")?)
                        .map_err(|_| StoreError::InvalidData("invalid draft end".into()))?,
                    text: row.try_get("text")?,
                })
            })
            .collect()
    }

    /// Returns contiguous upload progress for all parts that have chunks.
    pub async fn upload_progress(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
    ) -> Result<Vec<UploadPartProgress>, StoreError> {
        let chunks = self.list_session_chunks(owner, session_id).await?;
        Ok(progress_from_chunks(&chunks))
    }

    /// Returns the current final transcript for one session track.
    pub async fn get_session_track_final_transcript(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        track: TrackRef,
    ) -> Result<Option<(TranscriptId, Transcript)>, StoreError> {
        let row = sqlx::query(
            "SELECT t.id, t.content FROM session_jobs sj \
             JOIN jobs j ON j.id = sj.job_id \
             JOIN transcripts t ON t.job_id = j.id AND t.status = 'final' \
             WHERE sj.session_id = $1 AND sj.stream_id = $2 AND sj.channel_index = $3 \
               AND sj.tenant_id = $4 AND sj.app_id = $5 AND j.status = 'succeeded' \
               AND t.tenant_id = $4 AND t.app_id = $5 \
             ORDER BY t.created_at DESC, t.id DESC LIMIT 1",
        )
        .bind(session_id.0)
        .bind(i32::from(track.stream_id))
        .bind(i32::from(track.channel_index))
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            let id: Uuid = row.try_get("id")?;
            let content: Value = row.try_get("content")?;
            let transcript: Transcript = serde_json::from_value(content)
                .map_err(|error| StoreError::InvalidData(format!("invalid transcript: {error}")))?;
            Ok((TranscriptId(id), transcript))
        })
        .transpose()
    }

    /// Returns the assembled audio object for one session track.
    pub async fn session_track_audio(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        track: TrackRef,
    ) -> Result<Option<AudioObject>, StoreError> {
        let row = sqlx::query(
            "SELECT a.id, a.destination, a.object_key, a.media_type, a.size_bytes \
             FROM session_jobs sj \
             JOIN jobs j ON j.id = sj.job_id \
             JOIN audio_objects a ON a.id = j.audio_id \
             WHERE sj.session_id = $1 AND sj.stream_id = $2 AND sj.channel_index = $3 \
               AND sj.tenant_id = $4 AND sj.app_id = $5 \
               AND a.tenant_id = $4 AND a.app_id = $5",
        )
        .bind(session_id.0)
        .bind(i32::from(track.stream_id))
        .bind(i32::from(track.channel_index))
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            Ok(AudioObject {
                id: AudioObjectId(row.try_get("id")?),
                destination: row.try_get("destination")?,
                object_key: row.try_get("object_key")?,
                media_type: row.try_get("media_type")?,
                size_bytes: row.try_get("size_bytes")?,
            })
        })
        .transpose()
    }

    /// Applies echo marks to a track's current final transcript and completes the work.
    pub async fn apply_track_echo(
        &self,
        claim: &Claim,
        track: TrackRef,
        transcript: &Transcript,
    ) -> Result<(), StoreError> {
        self.apply_track_echo_with_usage(claim, track, transcript, None)
            .await
    }

    /// Applies echo marks and appends usage in the completion transaction.
    pub async fn apply_track_echo_with_usage(
        &self,
        claim: &Claim,
        track: TrackRef,
        transcript: &Transcript,
        usage: Option<&crate::NewUsageRecord>,
    ) -> Result<(), StoreError> {
        let content = serde_json::to_value(transcript)
            .map_err(|error| StoreError::InvalidData(format!("invalid transcript: {error}")))?;
        let mut tx = self.pool.begin().await?;
        let session_id: Option<Uuid> = sqlx::query_scalar(
            "SELECT session_id FROM jobs \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3",
        )
        .bind(claim.job_id.0)
        .bind(claim.resource_owner.tenant_id.0)
        .bind(claim.resource_owner.app_id.0)
        .fetch_optional(&mut *tx)
        .await?
        .flatten();
        let session_id = session_id
            .ok_or_else(|| StoreError::Validation("track echo job has no session".into()))?;
        sqlx::query("SELECT id FROM sessions WHERE id = $1 FOR UPDATE")
            .bind(session_id)
            .execute(&mut *tx)
            .await?;
        let updated = sqlx::query(
            "UPDATE transcripts t \
             SET content = $4, updated_at = now() \
             FROM session_jobs sj, jobs j \
             WHERE t.job_id = j.id AND sj.job_id = j.id \
               AND t.status = 'final' \
               AND sj.session_id = $1 AND sj.stream_id = $2 AND sj.channel_index = $3 \
               AND sj.tenant_id = $5 AND sj.app_id = $6 \
               AND t.tenant_id = $5 AND t.app_id = $6 \
             RETURNING t.id",
        )
        .bind(session_id)
        .bind(i32::from(track.stream_id))
        .bind(i32::from(track.channel_index))
        .bind(&content)
        .bind(claim.resource_owner.tenant_id.0)
        .bind(claim.resource_owner.app_id.0)
        .fetch_all(&mut *tx)
        .await?;
        if updated.is_empty() {
            return Err(StoreError::Validation(
                "final transcript not found for track echo".into(),
            ));
        }
        if updated.len() > 1 {
            tracing::warn!(
                count = updated.len(),
                "multiple final transcript rows matched track echo update"
            );
        }
        let completed = sqlx::query(
            "UPDATE work_items \
             SET status = 'succeeded', result = $1, lease_owner = NULL, \
                 lease_expires_at = NULL, last_error = NULL, updated_at = now() \
             WHERE id = $2 AND kind = 'track_echo' AND status = 'leased' \
               AND lease_owner = $3 AND fencing_token = $4 AND lease_expires_at > now()",
        )
        .bind(serde_json::json!({"updated": true}))
        .bind(claim.work_id.0)
        .bind(&claim.owner)
        .bind(claim.fencing_token)
        .execute(&mut *tx)
        .await?;
        if completed.rows_affected() != 1 {
            return Err(StoreError::LeaseLost);
        }
        let succeeded = sqlx::query(
            "UPDATE jobs SET status = 'succeeded', updated_at = now() \
             WHERE id = $1 AND NOT EXISTS ( \
                 SELECT 1 FROM work_items WHERE job_id = $1 \
                 AND status IN ('pending', 'leased') \
             ) RETURNING 1",
        )
        .bind(claim.job_id.0)
        .fetch_optional(&mut *tx)
        .await?
        .is_some();
        if succeeded {
            crate::webhooks::emit_webhook_event_tx(
                &mut tx,
                claim.resource_owner,
                "job.succeeded",
                serde_json::json!({"job_id": claim.job_id}),
            )
            .await?;
        }
        flush_deferred_local_transcript_tx(
            &mut tx,
            claim.resource_owner,
            SessionId(session_id),
            track,
        )
        .await?;
        super::emit_recording_status_event(&mut tx, claim.job_id.0).await?;
        if let Some(usage) = usage {
            crate::append_usage_tx(&mut tx, usage).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Deletes a recording and its session-owned data, returning store objects to remove.
    pub async fn delete_recording(
        &self,
        owner: ResourceOwner,
        id: RecordingId,
    ) -> Result<Option<RecordingDeletion>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let Some((deletion, quota_reservation)) =
            delete_recording_in_tx(&mut tx, Some(owner), id).await?
        else {
            return Ok(None);
        };
        tx.commit().await?;
        if let Some(id) = quota_reservation {
            self.release_quota(id).await?;
        }
        Ok(Some(deletion))
    }

    /// Returns final transcript rows (including superseded finals) for a session.
    pub async fn list_final_transcript_history(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
    ) -> Result<Vec<(Option<u16>, Option<u16>, String, Value, String)>, StoreError> {
        let rows = sqlx::query(
            "SELECT t.stream_id, t.channel_index, t.status, t.content, t.created_at::text \
             FROM transcripts t JOIN jobs j ON j.id = t.job_id \
             WHERE j.session_id = $1 AND t.status IN ('final', 'superseded') \
               AND t.tenant_id = $2 AND t.app_id = $3 \
             ORDER BY t.stream_id NULLS FIRST, t.channel_index NULLS FIRST, \
                      t.created_at DESC, t.id DESC",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                let content: Value = row.try_get("content")?;
                let transcript: Transcript = serde_json::from_value(content).map_err(|error| {
                    StoreError::InvalidData(format!("invalid transcript: {error}"))
                })?;
                let content = serde_json::to_value(&transcript).map_err(|error| {
                    StoreError::InvalidData(format!("invalid transcript: {error}"))
                })?;
                Ok((
                    row.try_get::<Option<i32>, _>("stream_id")?
                        .and_then(|value| u16::try_from(value).ok()),
                    row.try_get::<Option<i32>, _>("channel_index")?
                        .and_then(|value| u16::try_from(value).ok()),
                    row.try_get("status")?,
                    content,
                    row.try_get("created_at")?,
                ))
            })
            .collect()
    }
}

/// Emits a deferred local transcript event and `transcript.ready` at most once.
async fn flush_deferred_local_transcript_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    session_id: SessionId,
    track: TrackRef,
) -> Result<bool, StoreError> {
    // Local completion holds this lock until its transcript insert commits.
    sqlx::query("SELECT id FROM sessions WHERE id = $1 FOR UPDATE")
        .bind(session_id.0)
        .execute(&mut **tx)
        .await?;
    let rows = sqlx::query(
        "SELECT t.id, t.job_id, t.content, r.id AS recording_id \
         FROM session_jobs sj \
         JOIN jobs j ON j.id = sj.job_id \
         JOIN transcripts t ON t.job_id = j.id AND t.status = 'final' \
         JOIN recordings r ON r.session_id = sj.session_id \
         WHERE sj.session_id = $1 AND sj.stream_id = $2 AND sj.channel_index = $3 \
           AND sj.tenant_id = $4 AND sj.app_id = $5 \
           AND j.status = 'succeeded' \
           AND t.tenant_id = $4 AND t.app_id = $5 \
         FOR UPDATE OF t",
    )
    .bind(session_id.0)
    .bind(i32::from(track.stream_id))
    .bind(i32::from(track.channel_index))
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_all(&mut **tx)
    .await?;
    if rows.is_empty() {
        return Ok(false);
    }
    if rows.len() != 1 {
        tracing::warn!(
            session_id = %session_id,
            count = rows.len(),
            "expected one final transcript for echo flush; skipping"
        );
        return Ok(false);
    }
    let row = &rows[0];
    let transcript_id: Uuid = row.try_get("id")?;
    let transcript_job: Option<Uuid> = row.try_get("job_id")?;
    let Some(transcript_job) = transcript_job else {
        tracing::warn!(session_id = %session_id, "final transcript has no job id for echo flush");
        return Ok(false);
    };
    let already_flushed: bool = sqlx::query_scalar(
        "SELECT EXISTS ( \
             SELECT 1 FROM webhook_events \
             WHERE event_type = 'transcript.ready' \
               AND data->>'transcript_id' = $1 AND data->>'job_id' = $2 \
               AND tenant_id = $3 AND app_id = $4 \
         )",
    )
    .bind(transcript_id.to_string())
    .bind(transcript_job.to_string())
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_one(&mut **tx)
    .await?;
    if already_flushed {
        return Ok(false);
    }
    let content: Value = row.try_get("content")?;
    let transcript: Transcript = serde_json::from_value(content)
        .map_err(|error| StoreError::InvalidData(format!("invalid transcript: {error}")))?;
    let default_content = serde_json::to_value(transcript.view(false))
        .map_err(|error| StoreError::InvalidData(format!("invalid transcript: {error}")))?;
    let recording_id: Uuid = row.try_get("recording_id")?;
    sqlx::query(
        "INSERT INTO recording_events \
         (recording_id, event_type, payload, tenant_id, app_id) \
         VALUES ($1, 'transcript', jsonb_build_object( \
             'status', 'final', 'transcript', $2::jsonb, \
             'stream_id', $3::bigint, 'channel_index', $4::bigint), $5, $6)",
    )
    .bind(recording_id)
    .bind(&default_content)
    .bind(i64::from(track.stream_id))
    .bind(i64::from(track.channel_index))
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .execute(&mut **tx)
    .await?;
    crate::webhooks::emit_webhook_event_tx(
        tx,
        owner,
        "transcript.ready",
        serde_json::json!({"transcript_id": transcript_id, "job_id": transcript_job}),
    )
    .await?;
    Ok(true)
}

/// Flushes local transcripts deferred behind a job that just failed terminally.
pub(crate) async fn flush_deferred_for_failed_job_tx(
    tx: &mut Transaction<'_, Postgres>,
    job_id: Uuid,
) -> Result<(), StoreError> {
    let job = sqlx::query("SELECT session_id, tenant_id, app_id FROM jobs WHERE id = $1")
        .bind(job_id)
        .fetch_optional(&mut **tx)
        .await?;
    let Some(job) = job else {
        return Ok(());
    };
    let Some(session_id) = job.try_get::<Option<Uuid>, _>("session_id")? else {
        return Ok(());
    };
    let owner = ResourceOwner {
        tenant_id: sap_domain::TenantId(job.try_get("tenant_id")?),
        app_id: sap_domain::AppId(job.try_get("app_id")?),
    };
    sqlx::query("SELECT id FROM sessions WHERE id = $1 FOR UPDATE")
        .bind(session_id)
        .execute(&mut **tx)
        .await?;
    let work = sqlx::query(
        "SELECT kind, input FROM work_items \
         WHERE job_id = $1 ORDER BY updated_at DESC, created_at DESC LIMIT 1",
    )
    .bind(job_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(work) = work else {
        return Ok(());
    };
    let kind: String = work.try_get("kind")?;
    let input: Value = work.try_get("input")?;
    if kind == WorkKind::TrackEcho.as_str() {
        let relationship = input
            .get("relationship")
            .cloned()
            .and_then(|value| serde_json::from_value::<TrackRelationship>(value).ok());
        if let Some(relationship) = relationship {
            flush_deferred_local_transcript_tx(
                tx,
                owner,
                SessionId(session_id),
                relationship.local,
            )
            .await?;
        }
        return Ok(());
    }
    if kind != WorkKind::Transcribe.as_str() && kind != WorkKind::AssembleSession.as_str() {
        return Ok(());
    }
    let stream = input.get("stream_id").and_then(Value::as_i64).unwrap_or(0);
    let channel = input
        .get("channel_index")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let relationships: Option<Value> = sqlx::query_scalar(
        "SELECT s.track_relationships FROM sessions s \
         JOIN recordings r ON r.session_id = s.id \
         WHERE s.id = $1 AND s.tenant_id = $2 AND s.app_id = $3",
    )
    .bind(session_id)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(relationships) = relationships else {
        return Ok(());
    };
    let Ok(relationships) = serde_json::from_value::<Vec<TrackRelationship>>(relationships) else {
        tracing::warn!(session_id = %session_id, "invalid track relationships on echo failure");
        return Ok(());
    };
    for relationship in relationships {
        if i64::from(relationship.remote.stream_id) == stream
            && i64::from(relationship.remote.channel_index) == channel
        {
            flush_deferred_local_transcript_tx(
                tx,
                owner,
                SessionId(session_id),
                relationship.local,
            )
            .await?;
        }
    }
    Ok(())
}

/// Whether a final transcript event/webhook must wait for declared local-track echo.
pub(crate) async fn track_transcript_deferred_for_echo_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    session_id: SessionId,
    stream_id: Option<i64>,
    channel_index: Option<i64>,
) -> Result<bool, StoreError> {
    let relationships: Option<Value> = sqlx::query_scalar(
        "SELECT s.track_relationships FROM sessions s \
         JOIN recordings r ON r.session_id = s.id \
         WHERE s.id = $1 AND s.tenant_id = $2 AND s.app_id = $3",
    )
    .bind(session_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(relationships) = relationships else {
        return Ok(false);
    };
    let Ok(relationships) = serde_json::from_value::<Vec<TrackRelationship>>(relationships) else {
        tracing::warn!(session_id = %session_id, "invalid track relationships during deferral check");
        return Ok(false);
    };
    let stream = stream_id.unwrap_or(0);
    let channel = channel_index.unwrap_or(0);
    for relationship in relationships {
        if i64::from(relationship.local.stream_id) != stream
            || i64::from(relationship.local.channel_index) != channel
        {
            continue;
        }
        let remote_status: Option<String> = sqlx::query_scalar(
            "SELECT j.status FROM session_jobs sj \
             JOIN jobs j ON j.id = sj.job_id \
             WHERE sj.session_id = $1 AND sj.stream_id = $2 AND sj.channel_index = $3 \
               AND sj.tenant_id = $4 AND sj.app_id = $5",
        )
        .bind(session_id.0)
        .bind(i32::from(relationship.remote.stream_id))
        .bind(i32::from(relationship.remote.channel_index))
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&mut **tx)
        .await?
        .flatten();
        if remote_status.is_some_and(|status| status != "failed") {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Schedules an echo post-processing job when both declared tracks are final.
pub(crate) async fn schedule_track_echo_if_ready_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    session_id: SessionId,
) -> Result<(), StoreError> {
    let row = sqlx::query(
        "SELECT s.policy, s.track_relationships, s.user_ref \
         FROM sessions s JOIN recordings r ON r.session_id = s.id \
         WHERE s.id = $1 AND s.tenant_id = $2 AND s.app_id = $3 \
         FOR UPDATE OF s",
    )
    .bind(session_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(());
    };
    let policy: Value = row.try_get("policy")?;
    let relationships_value: Value = row.try_get("track_relationships")?;
    let relationships: Vec<TrackRelationship> = serde_json::from_value(relationships_value)
        .map_err(|error| {
            StoreError::InvalidData(format!("invalid track relationships: {error}"))
        })?;
    let user_ref: Option<String> = row.try_get("user_ref")?;
    if relationships.is_empty() {
        return Ok(());
    }
    let queue = policy
        .get("queue")
        .and_then(Value::as_str)
        .unwrap_or("default")
        .to_owned();
    let priority = i16::try_from(policy.get("priority").and_then(Value::as_i64).unwrap_or(0))
        .unwrap_or(0)
        .clamp(0, 2);
    for relationship in relationships {
        let ready: bool = sqlx::query_scalar(
            "SELECT EXISTS ( \
                 SELECT 1 FROM session_jobs sj \
                 JOIN jobs j ON j.id = sj.job_id \
                 JOIN transcripts t ON t.job_id = j.id AND t.status = 'final' \
                 WHERE sj.session_id = $1 AND sj.stream_id = $2 AND sj.channel_index = $3 \
                   AND sj.tenant_id = $6 AND sj.app_id = $7 \
                   AND j.status = 'succeeded' AND t.tenant_id = $6 AND t.app_id = $7 \
             ) AND EXISTS ( \
                 SELECT 1 FROM session_jobs sj \
                 JOIN jobs j ON j.id = sj.job_id \
                 JOIN transcripts t ON t.job_id = j.id AND t.status = 'final' \
                 WHERE sj.session_id = $1 AND sj.stream_id = $4 AND sj.channel_index = $5 \
                   AND sj.tenant_id = $6 AND sj.app_id = $7 \
                   AND j.status = 'succeeded' AND t.tenant_id = $6 AND t.app_id = $7 \
             )",
        )
        .bind(session_id.0)
        .bind(i32::from(relationship.local.stream_id))
        .bind(i32::from(relationship.local.channel_index))
        .bind(i32::from(relationship.remote.stream_id))
        .bind(i32::from(relationship.remote.channel_index))
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_one(&mut **tx)
        .await?;
        if !ready {
            continue;
        }
        let relationship_value = serde_json::to_value(relationship)
            .map_err(|error| StoreError::InvalidData(error.to_string()))?;
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS ( \
                 SELECT 1 FROM work_items w JOIN jobs j ON j.id = w.job_id \
                 WHERE j.session_id = $1 AND j.tenant_id = $2 AND j.app_id = $3 \
                   AND w.kind = 'track_echo' AND w.status IN ('pending', 'leased') \
                   AND w.input->'relationship' = $4::jsonb \
             )",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(&relationship_value)
        .fetch_one(&mut **tx)
        .await?;
        if active {
            continue;
        }
        let local_audio_id: Option<Uuid> = sqlx::query_scalar(
            "SELECT j.audio_id FROM session_jobs sj \
             JOIN jobs j ON j.id = sj.job_id \
             WHERE sj.session_id = $1 AND sj.stream_id = $2 AND sj.channel_index = $3 \
               AND sj.tenant_id = $4 AND sj.app_id = $5",
        )
        .bind(session_id.0)
        .bind(i32::from(relationship.local.stream_id))
        .bind(i32::from(relationship.local.channel_index))
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&mut **tx)
        .await?
        .flatten();
        let job_id = JobId::new();
        let trace_parent = sap_telemetry::current_traceparent();
        sqlx::query(
            "INSERT INTO jobs \
             (id, session_id, audio_id, policy, status, queue, priority, tenant_id, app_id, \
              user_ref, trace_parent) \
             VALUES ($1, $2, $3, $4, 'queued', $5, $6, $7, $8, $9, $10)",
        )
        .bind(job_id.0)
        .bind(session_id.0)
        .bind(local_audio_id)
        .bind(&policy)
        .bind(&queue)
        .bind(priority)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(&user_ref)
        .bind(trace_parent.as_deref())
        .execute(&mut **tx)
        .await?;
        let input = serde_json::json!({
            "session_id": session_id,
            "relationship": relationship,
        });
        sqlx::query(
            "INSERT INTO work_items \
             (id, job_id, kind, input, status, max_attempts, queue, priority, tenant_id, app_id) \
             VALUES ($1, $2, $3, $4, 'pending', 3, $5, $6, $7, $8)",
        )
        .bind(WorkId::new().0)
        .bind(job_id.0)
        .bind(WorkKind::TrackEcho.as_str())
        .bind(&input)
        .bind(&queue)
        .bind(priority)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(&mut **tx)
        .await?;
        crate::webhooks::emit_webhook_event_tx(
            tx,
            owner,
            "job.created",
            serde_json::json!({"job_id": job_id, "audio_id": local_audio_id}),
        )
        .await?;
    }
    Ok(())
}

/// Schedules transcription jobs for a closed session inside an existing transaction.
pub async fn create_session_transcription_jobs_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    session_id: SessionId,
    policy: &Value,
) -> Result<Vec<sap_domain::JobId>, StoreError> {
    use sap_domain::{JobId, WorkId, WorkKind};
    let session_row = sqlx::query(
        "SELECT status, user_ref FROM sessions \
         WHERE id = $1 AND tenant_id = $2 AND app_id = $3 FOR UPDATE",
    )
    .bind(session_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(|| StoreError::NotFound("session not found".into()))?;
    let status: String = session_row.try_get("status")?;
    let session_user_ref: Option<String> = session_row.try_get("user_ref")?;
    if status != "closed" {
        return Err(StoreError::Validation(
            "recording input is still open".into(),
        ));
    }
    let active_transcription: bool = sqlx::query_scalar(
        "SELECT EXISTS ( \
             SELECT 1 FROM jobs j \
             WHERE j.session_id = $1 AND j.tenant_id = $2 AND j.app_id = $3 \
               AND j.status IN ('queued', 'running') \
               AND EXISTS ( \
                   SELECT 1 FROM work_items w \
                   WHERE w.job_id = j.id AND w.kind <> 'track_echo' \
               ) \
         )",
    )
    .bind(session_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_one(&mut **tx)
    .await?;
    if active_transcription {
        return Err(StoreError::Validation(
            "recording already has active transcription".into(),
        ));
    }
    let echo_active: bool = sqlx::query_scalar(
        "SELECT EXISTS ( \
             SELECT 1 FROM jobs j JOIN work_items w ON w.job_id = j.id \
             WHERE j.session_id = $1 AND j.tenant_id = $2 AND j.app_id = $3 \
               AND j.status IN ('queued', 'running') AND w.kind = 'track_echo' \
         )",
    )
    .bind(session_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_one(&mut **tx)
    .await?;
    if echo_active {
        return Err(StoreError::Validation(
            "recording echo post-processing is still running".into(),
        ));
    }
    let rows = sqlx::query(
        "SELECT sj.stream_id, sj.channel_index, j.audio_id \
         FROM session_jobs sj JOIN jobs j ON j.id = sj.job_id \
         WHERE sj.session_id = $1 AND sj.tenant_id = $2 AND sj.app_id = $3 \
         ORDER BY sj.stream_id, sj.channel_index",
    )
    .bind(session_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_all(&mut **tx)
    .await?;
    if rows.is_empty() {
        return Err(StoreError::Validation(
            "recording has no assembled audio".into(),
        ));
    }
    let quota_reservation = Uuid::now_v7();
    crate::quotas::reserve_quota_in_tx(
        tx,
        quota_reservation,
        owner,
        session_user_ref.as_deref(),
        &[crate::QuotaRequest {
            dimension: "concurrent_jobs".into(),
            amount: i64::try_from(rows.len()).unwrap_or(i64::MAX),
        }],
        86_400,
    )
    .await?;
    Store::reserve_spend_in_tx(
        tx,
        owner.tenant_id,
        quota_reservation,
        rust_decimal::Decimal::ZERO,
        false,
    )
    .await?;
    let source: Option<String> = sqlx::query_scalar(
        "SELECT source FROM recordings \
         WHERE session_id = $1 AND tenant_id = $2 AND app_id = $3",
    )
    .bind(session_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_optional(&mut **tx)
    .await?;
    let (default_queue, default_priority) = match source.as_deref() {
        Some("live") => (QUEUE_LIVE_FINAL, 2),
        Some("upload") => (QUEUE_RECORDINGS, 0),
        _ => ("default", 0),
    };
    let queue = policy
        .get("queue")
        .and_then(Value::as_str)
        .map_or_else(|| default_queue.to_owned(), str::to_owned);
    if queue.is_empty()
        || queue.len() > 64
        || !queue
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(StoreError::Validation(
            "queue must be 1-64 characters from letters, digits, '.', '_', or '-'".into(),
        ));
    }
    let priority = policy
        .get("priority")
        .and_then(Value::as_i64)
        .map_or(default_priority, |value| {
            i16::try_from(value).unwrap_or(0).clamp(0, 2)
        });
    let mut jobs = Vec::with_capacity(rows.len());
    for row in rows {
        let audio_id: Option<Uuid> = row.try_get("audio_id")?;
        let audio_id = audio_id.ok_or_else(|| {
            StoreError::Validation("recording has not finished assembling audio".into())
        })?;
        let stream_id: i32 = row.try_get("stream_id")?;
        let channel_index: i32 = row.try_get("channel_index")?;
        let job_id = JobId::new();
        let trace_parent = sap_telemetry::current_traceparent();
        sqlx::query(
            "INSERT INTO jobs \
             (id, session_id, audio_id, policy, status, queue, priority, tenant_id, app_id, \
              user_ref, quota_reservation_id, trace_parent) \
             VALUES ($1, $2, $3, $4, 'queued', $5, $6, $7, $8, $9, $10, $11)",
        )
        .bind(job_id.0)
        .bind(session_id.0)
        .bind(audio_id)
        .bind(policy)
        .bind(&queue)
        .bind(priority)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(&session_user_ref)
        .bind(quota_reservation)
        .bind(trace_parent.as_deref())
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "INSERT INTO work_items \
             (id, job_id, kind, input, status, max_attempts, queue, priority, tenant_id, app_id) \
             VALUES ($1, $2, $3, $4::jsonb || jsonb_build_object( \
                'stream_id', $5::bigint, 'channel_index', $6::bigint), \
                'pending', 3, $7, $8, $9, $10)",
        )
        .bind(WorkId::new().0)
        .bind(job_id.0)
        .bind(WorkKind::Transcribe.as_str())
        .bind(policy)
        .bind(i64::from(stream_id))
        .bind(i64::from(channel_index))
        .bind(&queue)
        .bind(priority)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "UPDATE session_jobs SET job_id = $1 WHERE session_id = $2 \
             AND stream_id = $3 AND channel_index = $4 \
             AND tenant_id = $5 AND app_id = $6",
        )
        .bind(job_id.0)
        .bind(session_id.0)
        .bind(stream_id)
        .bind(channel_index)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(&mut **tx)
        .await?;
        crate::webhooks::emit_webhook_event_tx(
            tx,
            owner,
            "job.created",
            serde_json::json!({"job_id": job_id, "audio_id": audio_id}),
        )
        .await?;
        jobs.push(job_id);
    }
    if let Some(first) = jobs.first() {
        sqlx::query(
            "UPDATE sessions SET final_job_id = $1 \
             WHERE id = $2 AND tenant_id = $3 AND app_id = $4",
        )
        .bind(first.0)
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(&mut **tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO recording_events \
         (recording_id, event_type, payload, tenant_id, app_id) \
         SELECT r.id, 'status', '{\"status\":\"processing\"}'::jsonb, \
                r.tenant_id, r.app_id \
         FROM recordings r \
         WHERE r.session_id = $1 AND r.tenant_id = $2 AND r.app_id = $3",
    )
    .bind(session_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .execute(&mut **tx)
    .await?;
    Ok(jobs)
}

pub(crate) async fn delete_recording_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    owner: Option<ResourceOwner>,
    id: RecordingId,
) -> Result<Option<(RecordingDeletion, Option<Uuid>)>, StoreError> {
    let row = if let Some(owner) = owner {
        sqlx::query(
            "SELECT session_id, tenant_id, app_id FROM recordings \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3 FOR UPDATE",
        )
        .bind(id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&mut **tx)
        .await?
    } else {
        sqlx::query(
            "SELECT session_id, tenant_id, app_id FROM recordings \
             WHERE id = $1 FOR UPDATE",
        )
        .bind(id.0)
        .fetch_optional(&mut **tx)
        .await?
    };
    let Some(row) = row else {
        return Ok(None);
    };
    let session_id: Uuid = row.try_get("session_id")?;
    let tenant_id: Uuid = row.try_get("tenant_id")?;
    let app_id: Uuid = row.try_get("app_id")?;
    sqlx::query("DELETE FROM live_tickets WHERE resource_kind = 'recording' AND resource_id = $1")
        .bind(id.0)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "DELETE FROM recording_reconnect_tokens \
         WHERE resource_kind = 'recording' AND resource_id = $1",
    )
    .bind(id.0)
    .execute(&mut **tx)
    .await?;
    let destination: String = sqlx::query_scalar(
        "SELECT destination FROM sessions \
         WHERE id = $1 AND tenant_id = $2 AND app_id = $3 FOR UPDATE",
    )
    .bind(session_id)
    .bind(tenant_id)
    .bind(app_id)
    .fetch_one(&mut **tx)
    .await?;
    let quota_reservation: Option<Uuid> = sqlx::query_scalar(
        "SELECT quota_reservation_id FROM sessions \
         WHERE id = $1 AND tenant_id = $2 AND app_id = $3",
    )
    .bind(session_id)
    .bind(tenant_id)
    .bind(app_id)
    .fetch_one(&mut **tx)
    .await?;
    let mut chunk_keys: Vec<String> = sqlx::query_scalar(
        "SELECT object_key FROM session_chunks \
         WHERE session_id = $1 AND tenant_id = $2 AND app_id = $3",
    )
    .bind(session_id)
    .bind(tenant_id)
    .bind(app_id)
    .fetch_all(&mut **tx)
    .await?;
    let cache_keys: Vec<String> = sqlx::query_scalar(
        "SELECT object_key FROM session_audio_cache \
         WHERE session_id = $1 AND tenant_id = $2 AND app_id = $3",
    )
    .bind(session_id)
    .bind(tenant_id)
    .bind(app_id)
    .fetch_all(&mut **tx)
    .await?;
    chunk_keys.extend(cache_keys);
    let audio_rows = sqlx::query(
        "SELECT DISTINCT a.id, a.destination, a.object_key, a.media_type, a.size_bytes \
         FROM audio_objects a \
         WHERE a.tenant_id = $2 AND a.app_id = $3 \
           AND (a.session_id = $1 \
             OR a.id IN (SELECT j.audio_id FROM jobs j \
                         WHERE j.session_id = $1 AND j.tenant_id = $2 \
                           AND j.app_id = $3 AND j.audio_id IS NOT NULL))",
    )
    .bind(session_id)
    .bind(tenant_id)
    .bind(app_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut audio = Vec::new();
    for audio_row in audio_rows {
        audio.push(AudioObject {
            id: AudioObjectId(audio_row.try_get("id")?),
            destination: audio_row.try_get("destination")?,
            object_key: audio_row.try_get("object_key")?,
            media_type: audio_row.try_get("media_type")?,
            size_bytes: audio_row.try_get("size_bytes")?,
        });
    }
    let job_ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM jobs \
         WHERE session_id = $1 AND tenant_id = $2 AND app_id = $3",
    )
    .bind(session_id)
    .bind(tenant_id)
    .bind(app_id)
    .fetch_all(&mut **tx)
    .await?;
    if !job_ids.is_empty() {
        sqlx::query(
            "DELETE FROM transcripts \
             WHERE job_id = ANY($1) AND tenant_id = $2 AND app_id = $3",
        )
        .bind(&job_ids)
        .bind(tenant_id)
        .bind(app_id)
        .execute(&mut **tx)
        .await?;
        sqlx::query("DELETE FROM jobs WHERE id = ANY($1) AND tenant_id = $2 AND app_id = $3")
            .bind(&job_ids)
            .bind(tenant_id)
            .bind(app_id)
            .execute(&mut **tx)
            .await?;
    }
    sqlx::query(
        "DELETE FROM transcripts \
         WHERE session_id = $1 AND tenant_id = $2 AND app_id = $3",
    )
    .bind(session_id)
    .bind(tenant_id)
    .bind(app_id)
    .execute(&mut **tx)
    .await?;
    for object in &audio {
        sqlx::query(
            "DELETE FROM audio_objects \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3",
        )
        .bind(object.id.0)
        .bind(tenant_id)
        .bind(app_id)
        .execute(&mut **tx)
        .await?;
    }
    sqlx::query("DELETE FROM recordings WHERE id = $1 AND tenant_id = $2 AND app_id = $3")
        .bind(id.0)
        .bind(tenant_id)
        .bind(app_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM sessions WHERE id = $1 AND tenant_id = $2 AND app_id = $3")
        .bind(session_id)
        .bind(tenant_id)
        .bind(app_id)
        .execute(&mut **tx)
        .await?;
    Ok(Some((
        RecordingDeletion {
            audio,
            chunk_keys: chunk_keys
                .into_iter()
                .map(|key| (destination.clone(), key))
                .collect(),
        },
        quota_reservation,
    )))
}

fn recording_from_row(row: sqlx::postgres::PgRow) -> Result<RecordingRecord, StoreError> {
    let source: String = row.try_get("source")?;
    Ok(RecordingRecord {
        id: RecordingId(row.try_get("id")?),
        session_id: SessionId(row.try_get("session_id")?),
        source: match source.as_str() {
            "live" => RecordingSource::Live,
            "upload" => RecordingSource::Upload,
            other => {
                return Err(StoreError::InvalidData(format!(
                    "unknown recording source: {other}"
                )));
            }
        },
        title: row.try_get("title")?,
        expected_size_bytes: row.try_get("expected_size_bytes")?,
        checksum_sha256: row.try_get("checksum_sha256")?,
        created_at: row.try_get("created_at")?,
    })
}

/// Computes contiguous progress from sequence-ordered chunks.
#[must_use]
pub fn progress_from_chunks(chunks: &[SessionChunk]) -> Vec<UploadPartProgress> {
    let mut parts: Vec<UploadPartProgress> = Vec::new();
    for chunk in chunks {
        let position = match parts.iter().position(|part| {
            part.stream_id == chunk.stream_id && part.channel_index == chunk.channel_index
        }) {
            Some(position) => position,
            None => {
                parts.push(UploadPartProgress {
                    stream_id: chunk.stream_id,
                    channel_index: chunk.channel_index,
                    acked_chunks: 0,
                    next_sequence: 0,
                    bytes_acked: 0,
                });
                parts.len() - 1
            }
        };
        let part = &mut parts[position];
        if chunk.sequence_index == part.acked_chunks {
            part.acked_chunks += 1;
            part.next_sequence = part.acked_chunks;
            part.bytes_acked += chunk.size_bytes;
        }
    }
    parts
}
