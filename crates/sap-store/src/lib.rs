//! Postgres persistence and transactional work claiming.

use std::time::Duration;

use sap_domain::{AudioObject, AudioObjectId, JobId, JobStatus, WorkId, WorkKind};
use serde_json::Value;
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

/// Errors returned by the store.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The database operation failed.
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    /// The schema migration failed.
    #[error("migration error: {0}")]
    Migration(#[from] sqlx::migrate::MigrateError),
    /// The caller no longer owns the work item.
    #[error("work lease was lost")]
    LeaseLost,
    /// Stored data did not match the domain model.
    #[error("invalid stored value: {0}")]
    InvalidData(String),
}

/// A work item claimed by one worker for a limited time.
#[derive(Debug, Clone)]
pub struct Claim {
    /// Work item identifier.
    pub work_id: WorkId,
    /// Job that owns this work.
    pub job_id: JobId,
    /// Operation to perform.
    pub kind: WorkKind,
    /// Operation-specific input.
    pub input: Value,
    /// Worker holding the lease.
    pub owner: String,
    /// Value that fences writes made under this lease.
    pub fencing_token: i64,
    /// Number of attempts made, including this one.
    pub attempts: i32,
}

/// Result of reporting a failed attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureOutcome {
    /// The work item is available to claim again.
    RetryScheduled,
    /// No attempts remain.
    Failed,
}

/// A job and the outcome currently available for it.
#[derive(Debug, Clone)]
pub struct JobSnapshot {
    /// Durable job record.
    pub job: sap_domain::Job,
    /// Successful result, when available.
    pub result: Option<Value>,
    /// Most recent failure message, if any.
    pub last_error: Option<String>,
}

/// Handle to the platform's Postgres database.
#[derive(Clone)]
pub struct Store {
    pool: PgPool,
}

impl Store {
    /// Connects to Postgres and applies embedded migrations.
    pub async fn connect(database_url: &str) -> Result<Self, StoreError> {
        let pool = PgPool::connect(database_url).await?;
        sqlx::migrate!("./migrations").run(&pool).await?;
        Ok(Self { pool })
    }

    /// Returns the connection pool for queries owned by other modules.
    #[must_use]
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Records immutable audio metadata.
    pub async fn create_audio(&self, audio: &AudioObject) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO audio_objects (id, destination, object_key, media_type, size_bytes) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(audio.id.0)
        .bind(&audio.destination)
        .bind(&audio.object_key)
        .bind(&audio.media_type)
        .bind(audio.size_bytes)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Returns metadata for an audio object.
    pub async fn get_audio(
        &self,
        audio_id: AudioObjectId,
    ) -> Result<Option<AudioObject>, StoreError> {
        let row = sqlx::query(
            "SELECT id, destination, object_key, media_type, size_bytes \
             FROM audio_objects WHERE id = $1",
        )
        .bind(audio_id.0)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(AudioObject {
            id: AudioObjectId(row.try_get("id")?),
            destination: row.try_get("destination")?,
            object_key: row.try_get("object_key")?,
            media_type: row.try_get("media_type")?,
            size_bytes: row.try_get("size_bytes")?,
        }))
    }

    /// Creates a job and its first pending work item atomically.
    pub async fn create_job(
        &self,
        audio_id: AudioObjectId,
        policy: Value,
    ) -> Result<JobId, StoreError> {
        let mut tx = self.pool.begin().await?;
        let job_id = JobId::new();
        sqlx::query(
            "INSERT INTO jobs (id, audio_id, policy, status) VALUES ($1, $2, $3, 'queued')",
        )
        .bind(job_id.0)
        .bind(audio_id.0)
        .bind(&policy)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO work_items (id, job_id, kind, input, status, max_attempts) \
             VALUES ($1, $2, $3, $4, 'pending', 3)",
        )
        .bind(WorkId::new().0)
        .bind(job_id.0)
        .bind(WorkKind::Transcribe.as_str())
        .bind(&policy)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(job_id)
    }

    /// Returns a job with its current result or latest error.
    pub async fn get_job(&self, job_id: JobId) -> Result<Option<JobSnapshot>, StoreError> {
        let row = sqlx::query(
            "SELECT j.id, j.audio_id, j.policy, j.status, w.result, w.last_error \
             FROM jobs j \
             LEFT JOIN LATERAL ( \
                 SELECT result, last_error FROM work_items \
                 WHERE job_id = j.id ORDER BY created_at DESC LIMIT 1 \
             ) w ON true \
             WHERE j.id = $1",
        )
        .bind(job_id.0)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let status_text: String = row.try_get("status")?;
        Ok(Some(JobSnapshot {
            job: sap_domain::Job {
                id: JobId(row.try_get("id")?),
                audio_id: AudioObjectId(row.try_get("audio_id")?),
                policy: row.try_get("policy")?,
                status: parse_job_status(&status_text)?,
            },
            result: row.try_get("result")?,
            last_error: row.try_get("last_error")?,
        }))
    }

    /// Claims one available or expired work item without blocking other workers.
    pub async fn claim(
        &self,
        worker: &str,
        kinds: &[WorkKind],
        lease: Duration,
    ) -> Result<Option<Claim>, StoreError> {
        let kind_names: Vec<&str> = kinds.iter().map(|kind| kind.as_str()).collect();
        let lease_ms = i64::try_from(lease.as_millis())
            .map_err(|_| StoreError::InvalidData("lease is too long".into()))?;
        let mut tx = self.pool.begin().await?;

        let failed_job_ids = sqlx::query_scalar::<_, Uuid>(
            "UPDATE work_items SET status = 'failed', lease_owner = NULL, \
             lease_expires_at = NULL, last_error = COALESCE(last_error, 'lease expired'), \
             updated_at = now() \
             WHERE status = 'leased' AND lease_expires_at <= now() AND attempts >= max_attempts \
             RETURNING job_id",
        )
        .fetch_all(&mut *tx)
        .await?;
        for job_id in failed_job_ids {
            fail_job_if_inactive(&mut tx, job_id).await?;
        }

        let row = sqlx::query(
            "WITH next AS ( \
                 SELECT id FROM work_items \
                 WHERE ((status = 'pending' AND available_at <= now()) \
                     OR (status = 'leased' AND lease_expires_at <= now())) \
                   AND attempts < max_attempts AND kind = ANY($1) \
                 ORDER BY available_at, created_at \
                 FOR UPDATE SKIP LOCKED LIMIT 1 \
             ) \
             UPDATE work_items w \
             SET status = 'leased', lease_owner = $2, \
                 lease_expires_at = now() + ($3 * interval '1 millisecond'), \
                 fencing_token = fencing_token + 1, attempts = attempts + 1, \
                 updated_at = now() \
             FROM next WHERE w.id = next.id \
             RETURNING w.id, w.job_id, w.kind, w.input, w.fencing_token, w.attempts",
        )
        .bind(&kind_names)
        .bind(worker)
        .bind(lease_ms)
        .fetch_optional(&mut *tx)
        .await?;

        let Some(row) = row else {
            tx.commit().await?;
            return Ok(None);
        };

        let kind_text: String = row.try_get("kind")?;
        let kind = parse_kind(&kind_text)?;
        let claim = Claim {
            work_id: WorkId(row.try_get("id")?),
            job_id: JobId(row.try_get("job_id")?),
            kind,
            input: row.try_get("input")?,
            owner: worker.to_owned(),
            fencing_token: row.try_get("fencing_token")?,
            attempts: row.try_get("attempts")?,
        };
        sqlx::query("UPDATE jobs SET status = 'running', updated_at = now() WHERE id = $1")
            .bind(claim.job_id.0)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Some(claim))
    }

    /// Extends a lease. Returns false if the caller no longer owns an active lease.
    pub async fn renew(&self, claim: &Claim, lease: Duration) -> Result<bool, StoreError> {
        let lease_ms = i64::try_from(lease.as_millis())
            .map_err(|_| StoreError::InvalidData("lease is too long".into()))?;
        let result = sqlx::query(
            "UPDATE work_items \
             SET lease_expires_at = now() + ($1 * interval '1 millisecond'), updated_at = now() \
             WHERE id = $2 AND status = 'leased' AND lease_owner = $3 \
               AND fencing_token = $4 AND lease_expires_at > now()",
        )
        .bind(lease_ms)
        .bind(claim.work_id.0)
        .bind(&claim.owner)
        .bind(claim.fencing_token)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Stores a result and completes the work item if this claim still owns it.
    pub async fn complete(&self, claim: &Claim, result: Value) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        let result_update = sqlx::query(
            "UPDATE work_items \
             SET status = 'succeeded', result = $1, lease_owner = NULL, \
                 lease_expires_at = NULL, last_error = NULL, updated_at = now() \
             WHERE id = $2 AND status = 'leased' AND lease_owner = $3 \
               AND fencing_token = $4 AND lease_expires_at > now()",
        )
        .bind(&result)
        .bind(claim.work_id.0)
        .bind(&claim.owner)
        .bind(claim.fencing_token)
        .execute(&mut *tx)
        .await?;
        if result_update.rows_affected() != 1 {
            return Err(StoreError::LeaseLost);
        }
        sqlx::query(
            "UPDATE jobs SET status = 'succeeded', updated_at = now() \
             WHERE id = $1 AND NOT EXISTS ( \
                 SELECT 1 FROM work_items WHERE job_id = $1 \
                 AND status IN ('pending', 'leased') \
             )",
        )
        .bind(claim.job_id.0)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Records a failed attempt, either scheduling a retry or failing the work.
    pub async fn fail(
        &self,
        claim: &Claim,
        error: &str,
        retry_after: Duration,
    ) -> Result<FailureOutcome, StoreError> {
        let retry_ms = i64::try_from(retry_after.as_millis())
            .map_err(|_| StoreError::InvalidData("retry delay is too long".into()))?;
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "UPDATE work_items \
             SET status = CASE WHEN attempts >= max_attempts THEN 'failed' ELSE 'pending' END, \
                 available_at = CASE WHEN attempts >= max_attempts THEN available_at \
                     ELSE now() + ($1 * interval '1 millisecond') END, \
                 lease_owner = NULL, lease_expires_at = NULL, last_error = $2, \
                 updated_at = now() \
             WHERE id = $3 AND status = 'leased' AND lease_owner = $4 \
               AND fencing_token = $5 AND lease_expires_at > now() \
             RETURNING status",
        )
        .bind(retry_ms)
        .bind(error)
        .bind(claim.work_id.0)
        .bind(&claim.owner)
        .bind(claim.fencing_token)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(StoreError::LeaseLost)?;
        let status: String = row.try_get("status")?;
        let outcome = if status == "failed" {
            FailureOutcome::Failed
        } else {
            FailureOutcome::RetryScheduled
        };
        if outcome == FailureOutcome::Failed {
            fail_job_if_inactive(&mut tx, claim.job_id.0).await?;
        }
        tx.commit().await?;
        Ok(outcome)
    }
}

async fn fail_job_if_inactive(
    tx: &mut Transaction<'_, Postgres>,
    job_id: Uuid,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE jobs SET status = 'failed', updated_at = now() \
         WHERE id = $1 AND NOT EXISTS ( \
             SELECT 1 FROM work_items WHERE job_id = $1 \
             AND status IN ('pending', 'leased') \
         )",
    )
    .bind(job_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn parse_kind(value: &str) -> Result<WorkKind, StoreError> {
    match value {
        "transcribe" => Ok(WorkKind::Transcribe),
        other => Err(StoreError::InvalidData(format!(
            "unknown work kind: {other}"
        ))),
    }
}

/// Maps a job status string from Postgres to the domain type.
pub fn parse_job_status(value: &str) -> Result<JobStatus, StoreError> {
    match value {
        "queued" => Ok(JobStatus::Queued),
        "running" => Ok(JobStatus::Running),
        "succeeded" => Ok(JobStatus::Succeeded),
        "failed" => Ok(JobStatus::Failed),
        other => Err(StoreError::InvalidData(format!(
            "unknown job status: {other}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::OnceLock;

    static TEST_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

    async fn store() -> (tokio::sync::MutexGuard<'static, ()>, Store) {
        let guard = TEST_LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;
        let url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
        let store = Store::connect(&url)
            .await
            .expect("connect to test database");
        sqlx::query("TRUNCATE audio_objects, jobs, work_items CASCADE")
            .execute(store.pool())
            .await
            .expect("clear test tables");
        (guard, store)
    }

    async fn queued_job(store: &Store) -> JobId {
        let audio = AudioObject {
            id: AudioObjectId::new(),
            destination: "local".into(),
            object_key: "a.wav".into(),
            media_type: "audio/wav".into(),
            size_bytes: 4,
        };
        store.create_audio(&audio).await.unwrap();
        store
            .create_job(audio.id, serde_json::json!({"language": "en"}))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn claim_is_exclusive_and_expired_leases_are_fenced() {
        let (_guard, store) = store().await;
        let job_id = queued_job(&store).await;

        let first = store
            .claim("one", &[WorkKind::Transcribe], Duration::from_secs(30))
            .await
            .unwrap()
            .expect("first claim");
        assert_eq!(first.job_id, job_id);
        assert!(
            store
                .claim("two", &[WorkKind::Transcribe], Duration::from_secs(30))
                .await
                .unwrap()
                .is_none()
        );

        sqlx::query("UPDATE work_items SET lease_expires_at = now() - interval '1 second'")
            .execute(store.pool())
            .await
            .unwrap();
        let second = store
            .claim("two", &[WorkKind::Transcribe], Duration::from_secs(30))
            .await
            .unwrap()
            .expect("expired lease is reclaimable");
        assert_eq!(second.fencing_token, first.fencing_token + 1);

        assert!(matches!(
            store
                .complete(&first, serde_json::json!({"stale": true}))
                .await,
            Err(StoreError::LeaseLost)
        ));
        store
            .complete(&second, serde_json::json!({"text": "ok"}))
            .await
            .unwrap();
        let snapshot = store.get_job(job_id).await.unwrap().unwrap();
        assert_eq!(snapshot.job.status, JobStatus::Succeeded);
        assert_eq!(snapshot.result, Some(serde_json::json!({"text": "ok"})));
    }

    #[tokio::test]
    async fn failed_attempts_retry_then_fail_the_job() {
        let (_guard, store) = store().await;
        let job_id = queued_job(&store).await;

        for attempt in 1..=3 {
            let claim = store
                .claim("worker", &[WorkKind::Transcribe], Duration::from_secs(30))
                .await
                .unwrap()
                .expect("attempt is claimable");
            assert_eq!(claim.attempts, attempt);
            let outcome = store
                .fail(&claim, "model unavailable", Duration::ZERO)
                .await
                .unwrap();
            let expected = if attempt == 3 {
                FailureOutcome::Failed
            } else {
                FailureOutcome::RetryScheduled
            };
            assert_eq!(outcome, expected);
        }

        let status: String = sqlx::query_scalar("SELECT status FROM jobs WHERE id = $1")
            .bind(job_id.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(status, "failed");
        assert!(
            store
                .claim("worker", &[WorkKind::Transcribe], Duration::from_secs(30))
                .await
                .unwrap()
                .is_none()
        );
    }
}
