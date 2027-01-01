//! Postgres persistence and transactional work claiming.

mod admin;
mod audit;
mod auth;
mod budget_alerts;
mod corrections;
mod costs;
mod email;
mod email_messages;
mod grants;
mod idempotency;
mod ledger;
mod lifecycle;
mod machines;
mod oauth;
mod oauth_registration;
mod ops;
mod performance;
mod privacy;
mod quotas;
mod recording_credentials;
mod recordings;
mod reporting;
mod settings;
mod signup;
mod storage;
mod tenant_apps;
mod tenant_reporting;
mod tenants;
mod webhooks;

mod spend;

pub use admin::{
    AdminAuditFilter, AdminAuditRecord, AdminKeyFilter, AdminKeyRecord, AppRecord, NewAdminAudit,
    OidcIdentityRecord, QuotaPolicyFilter, QuotaPolicyRecord,
};
pub use audit::{
    AuditChainBreak, AuditOutboxEntry, AuditQuery, AuditVerification, ModelAuditRecord,
    NewModelAuditRecord, append_model_audit_tx,
};
pub use auth::{ApiKeyPrincipal, OidcPrincipal};
pub use budget_alerts::{
    BudgetAlertEventRecord, BudgetAlertTransition, TenantBudgetAlertAmount,
    TenantBudgetAlertsStatus,
};
pub use corrections::{CorrectionEnqueueOutcome, CorrectionWindowCounts, CorrectionWindowRecord};
pub use costs::{
    CostGeneration, CostMarkupRecord, CostRecalculation, MachineCostReconciliationResult,
};
pub use email::{
    ClaimedEmail, EMAIL_RETRY_WINDOW_HOURS, EmailFailureKind, EmailPriority, EmailStatsFilter,
    EmailStatsRow, EmailSuppressionRecord, MAX_EMAIL_ATTEMPTS, NewEmailMessage,
    encryption_key_from_environment as email_encryption_key_from_environment,
    normalize_email_address, redact_email_addresses,
};
pub use email_messages::{
    EmailContactPreferences, EmailContactPurpose, EmailContactRecord, EmailMessageKind,
    EmailVerificationPolicy, EmailVerificationResult, generate_email_token, hash_email_token,
    valid_email_token,
};
pub use grants::{
    ConsumedTicket, GrantPrincipal, create_resource_grant_tx, issue_live_ticket_tx,
    issue_principal_live_ticket_tx, revoke_resource_grant_tx,
};
pub use idempotency::{IdempotentClaim, IdempotentResponse};
pub(crate) use ledger::append_usage_tx;
pub use ledger::{
    NewUsageRecord, SHARED_OVERHEAD_TENANT_ID, UsageRollupRebuild, resolve_app_user_in_tx,
};
pub use lifecycle::{ModelPromotion, ModelVersionRecord};
pub use machines::{MachineHeartbeatRecord, MachineHourReconciliation};
pub use oauth::{
    NewOAuthClient, NewOAuthClientKey, OAuthClientAuthRecord, OAuthClientKeyRecord,
    OAuthClientRecord, OAuthTokenPrincipal, create_oauth_client_tx,
};
pub use oauth_registration::{
    NewOAuthRegistrationToken, OAuthClientUpdate, OAuthRegistrationTokenRecord, RegistrationLimits,
};
pub use ops::{
    AdminJobFilter, AdminJobModelRecord, AdminJobRecord, AdminModelEvaluationFilter,
    AdminModelEvaluationRecord, AdminModelShadowFilter, AdminModelShadowRecord,
    AdminWorkQueueRecord, AdminWorkerRecord, NewAdminModelEvaluation, NewAdminShadowResult,
};
pub use performance::{QueueDepth, record_queue_depths};
pub use privacy::{PrivacyAudioLinkRecord, PrivacyJobRecord, UserDeletionPlan, privacy_link_hash};
pub use quotas::{
    QuotaRequest, RateLimitDecision, reserve_quota_in_tx, reserve_quota_in_tx_with_spend,
};
pub use recording_credentials::{ReconnectOutcome, ReconnectTokenRecord};
pub use reporting::{
    AdminCostFilter, AdminCostGroup, AdminCostRow, AdminCostTotals, AdminMachineCostFilter,
    AdminMachineCostRow, AdminOverheadFilter, AdminOverheadRow, AdminPerformanceData,
    AdminPerformanceFilter, AdminPerformanceSeries, AdminReportCursor, AdminReportStep,
    AdminUsageFilter, AdminUsageGroup, AdminUsageIndicators, AdminUsageRow,
};
pub use settings::{
    ModelEvaluationGateRecord, NewSettingsVersion, SettingsAlertRecord, SettingsNodeRecord,
    SettingsVersionRecord, TenantSettingOverrideRecord,
};
pub use signup::{
    NewSignupCredential, NewTenantInvite, OpenSignupPolicy, SignupCompletion, SignupPresets,
    SignupRequestRecord, TenantInviteRecord,
};
pub use spend::{
    PendingSpendPeriod, SpendDefaultsInput, TenantSpendDefaults, TenantSpendRecord,
    TenantSpendStatus,
};
pub use storage::{
    MultipartUploadRecord, NetworkTransfer, StorageDeletionOutcome, StorageDeletionSource,
    StorageObjectKind, StorageObjectRecord, StorageRequestUsage, StorageSettlement,
    TemporaryDiskUsage,
};
pub use tenant_apps::{
    AdminAuditEvent, AppDeletionImpact, TenantAppRecord, TenantQuotaPolicyRecord,
    TenantQuotaUsageRecord, create_app_api_key_tx, create_tenant_app_tx, record_admin_audit_tx,
};
pub use tenants::{ApiKeyMetadata, TenantDeletionPlan, TenantRecord};
pub use webhooks::{
    ClaimedDelivery, ClaimedVerification, EVENT_TYPES, WebhookDelivery, WebhookEndpoint,
    create_webhook_endpoint_tx, emit_webhook_event_tx, redeliver_webhook_tx,
    rotate_webhook_secret_tx, verify_webhook_endpoint_tx,
};

pub use recordings::{
    PrunedObjects, RecordingDeletion, RecordingEventRecord, RecordingRecord, SessionDeletion,
    UploadPartProgress, create_recording_tx, create_session_transcription_jobs_tx,
    progress_from_chunks,
};
pub use tenant_reporting::{
    CostReportRow, RecordingCostAdjustment, RecordingCostRecord, RecordingCostStatus, ReportGroup,
    ReportPage, ReportQuery, ReportStep, UsageReportRow, canonical_groups,
};

use std::collections::HashMap;
use std::time::{Duration, Instant};

use sap_domain::{
    AudioObject, AudioObjectId, ConversationId, ConversationState, DraftAnnotation, DraftMode,
    JobId, JobStatus, QUEUE_LIVE_FINAL, QUEUE_RECORDINGS, RecordingId, RecordingSource,
    ResourceOwner, SessionId, SessionStatus, SpeakerId, SpeakerSampleId, TenantId,
    TrackRelationship, Transcript, TranscriptId, TurnId, WorkId, WorkKind, derive_recording_status,
    validate_track_relationships,
};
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
    /// The caller supplied an invalid value.
    #[error("validation error: {0}")]
    Validation(String),
    /// Publishing a lifecycle manifest file failed.
    #[error("{0}")]
    Lifecycle(String),
    /// The resource does not exist in the caller's scope.
    #[error("resource not found: {0}")]
    NotFound(String),
    /// Required deployment configuration is missing or invalid.
    #[error("configuration error: {0}")]
    Configuration(String),
    /// The request conflicts with existing state for the same operation.
    #[error("conflict: {0}")]
    Conflict(String),
    /// The caller or credential is not permitted to perform the operation.
    #[error("forbidden: {0}")]
    Forbidden(String),
    /// A quota policy denied or exhausted a requested amount.
    #[error("quota exceeded: {dimension}")]
    QuotaExceeded {
        /// Quota dimension that blocked the request.
        dimension: String,
        /// Human-readable retry time for windowed limits.
        retry_at: Option<String>,
        /// True for a permanent zero-limit policy.
        hard: bool,
    },
    /// The tenant's spend limit has been reached.
    #[error("spend limit exceeded; resets at {reset_at}")]
    SpendLimitExceeded {
        /// RFC 3339 UTC reset time of the current spend period.
        reset_at: String,
    },
}

pub(crate) fn map_constraint_error(error: sqlx::Error, message: &str) -> StoreError {
    if let Some(database) = error.as_database_error()
        && matches!(database.code().as_deref(), Some("23505" | "23503"))
    {
        return StoreError::Conflict(message.into());
    }
    StoreError::Database(error)
}

/// A caller-owned speaker identity.
#[derive(Debug, Clone)]
pub struct SpeakerRecord {
    /// Platform identifier.
    pub id: SpeakerId,
    /// Identifier owned by the calling system.
    pub external_id: String,
    /// Optional display name.
    pub display_name: Option<String>,
    /// Candidate names used for in-transcript name replacement.
    pub candidate_names: Vec<String>,
}

/// A stored speaker sample and its retained audio object.
#[derive(Debug, Clone)]
pub struct SpeakerSampleRecord {
    /// Sample identifier.
    pub id: SpeakerSampleId,
    /// Speaker that owns the sample.
    pub speaker_id: SpeakerId,
    /// Retained audio object.
    pub audio: AudioObject,
    /// Embedding computed from the sample audio.
    pub embedding: Vec<f32>,
    /// Identifier of the embedding model that produced `embedding`.
    pub embedding_model: String,
}

/// A stored speaker sample whose embedding was produced by another model.
#[derive(Debug, Clone)]
pub struct StaleSpeakerSample {
    /// Sample identifier to update.
    pub sample_id: SpeakerSampleId,
    /// Owning tenant and app.
    pub owner: ResourceOwner,
    /// Owning speaker.
    pub speaker_id: SpeakerId,
    /// Retained audio object used to recompute the embedding.
    pub audio: AudioObject,
    /// Embedding model currently recorded on the sample.
    pub embedding_model: String,
}
/// A final transcript for one session stream/channel.
#[derive(Debug, Clone)]
pub struct SessionTranscript {
    /// Stream identifier for multi-stream sessions.
    pub stream_id: Option<u16>,
    /// Channel identifier for multi-channel sessions.
    pub channel_index: Option<u16>,
    /// Transcript content.
    pub transcript: Transcript,
}

/// Latest provisional transcript and processed audio position for one live track.
#[derive(Debug, Clone)]
pub struct SessionProvisionalTranscript {
    /// Stream identifier for multi-stream sessions.
    pub stream_id: Option<u16>,
    /// Channel identifier for multi-channel sessions.
    pub channel_index: Option<u16>,
    /// Number of 16 kHz mono samples already consumed by live ASR.
    pub processed_samples: Option<u64>,
    /// Provisional transcript content.
    pub transcript: Transcript,
}

/// A durable conversational agent session.
#[derive(Debug, Clone)]
pub struct ConversationRecord {
    /// Conversation identifier.
    pub id: ConversationId,
    /// Underlying live session.
    pub session_id: SessionId,
    /// Current lifecycle.
    pub state: ConversationState,
    /// Agent configuration such as voice, language, and wake phrases.
    pub config: Value,
}

/// One persisted user/assistant exchange.
#[derive(Debug, Clone)]
pub struct TurnRecord {
    /// Turn identifier.
    pub id: TurnId,
    /// Owning conversation.
    pub conversation_id: ConversationId,
    /// Caller-provided user text.
    pub user_text: String,
    /// Agent reply text.
    pub assistant_text: String,
}

/// A speaker and all sample embeddings used for matching.
#[derive(Debug, Clone)]
pub struct SpeakerWithEmbeddings {
    /// Speaker identity.
    pub speaker: SpeakerRecord,
    /// Sample embeddings.
    pub embeddings: Vec<Vec<f32>>,
}

/// A durable live session.
#[derive(Debug, Clone)]
pub struct SessionRecord {
    /// Session identifier.
    pub id: SessionId,
    /// Audio destination for chunks.
    pub destination: String,
    /// Who may supply provisional transcript text.
    pub draft_mode: DraftMode,
    /// Media type of the concatenated session audio.
    pub media_type: String,
    /// Processing policy carried to final processing.
    pub policy: Value,
    /// Current session lifecycle.
    pub status: SessionStatus,
    /// Assembly/transcription job created on close.
    pub final_job_id: Option<JobId>,
    /// Caller-declared local/remote track relationships.
    pub track_relationships: Vec<TrackRelationship>,
}

/// One stored audio chunk belonging to a session.
#[derive(Debug, Clone)]
pub struct SessionChunk {
    /// Stream identifier.
    pub stream_id: u16,
    /// Channel identifier.
    pub channel_index: u16,
    /// Client-assigned order.
    pub sequence_index: u64,
    /// Object key in the session's destination.
    pub object_key: String,
    /// Payload size in bytes.
    pub size_bytes: i64,
    /// Hex-encoded SHA-256 of the payload, when supplied by a checked upload.
    pub checksum_sha256: Option<String>,
}

/// One decoded 16 kHz PCM cache segment belonging to a session track.
#[derive(Debug, Clone)]
pub struct SessionAudioCacheSegment {
    /// Stream identifier.
    pub stream_id: u16,
    /// Channel identifier.
    pub channel_index: u16,
    /// Inclusive start sample offset in mono 16 kHz PCM.
    pub start_sample: u64,
    /// Exclusive end sample offset in mono 16 kHz PCM.
    pub end_sample: u64,
    /// Object key in the session's destination.
    pub object_key: String,
    /// Payload size in bytes.
    pub size_bytes: i64,
}

/// Result of finalizing one assembled session track.
#[derive(Debug, Clone)]
pub struct AssemblyCompletion {
    /// Retained assembled audio object identifier.
    pub audio_id: AudioObjectId,
    /// Derived cache objects removed from the store metadata.
    pub deleted_object_keys: Vec<String>,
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
    /// Tenant and app that own the claimed work.
    pub resource_owner: ResourceOwner,
    /// Worker holding the lease.
    pub owner: String,
    /// Value that fences writes made under this lease.
    pub fencing_token: i64,
    /// Number of attempts made, including this one.
    pub attempts: i32,
    /// Queue partition the claim came from.
    pub queue: String,
    /// Time the work item spent waiting in the queue before this claim.
    pub queue_age: Duration,
    /// Time the work item waited in the queue before this claim.
    pub wait: Duration,
    /// W3C traceparent captured when the job was created.
    pub trace_parent: Option<String>,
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
fn validate_embedding(embedding: &[f32]) -> Result<Vec<f64>, StoreError> {
    if embedding.is_empty() || embedding.len() > 4096 {
        return Err(StoreError::Validation(
            "embedding must contain between 1 and 4096 values".into(),
        ));
    }
    if embedding.iter().any(|value| !value.is_finite()) {
        return Err(StoreError::Validation(
            "embedding must contain finite values".into(),
        ));
    }
    Ok(embedding.iter().map(|value| f64::from(*value)).collect())
}

#[derive(Clone)]
pub struct Store {
    pool: PgPool,
    webhook_key: Option<[u8; 32]>,
    email_key: Option<[u8; 32]>,
}

async fn trace_db<T>(
    operation: &'static str,
    future: impl std::future::Future<Output = Result<T, StoreError>>,
) -> Result<T, StoreError> {
    let mut span =
        sap_telemetry::start_span(&format!("db {operation}"), sap_telemetry::SpanKind::Client);
    span.add_attribute("db.system", "postgresql");
    span.add_attribute("db.operation.name", operation);
    let started = Instant::now();
    let context = span.context();
    let result = sap_telemetry::with_trace_context(context, future).await;
    let duration = started.elapsed();
    let status = if result.is_ok() { "ok" } else { "error" };
    sap_telemetry::record_duration(
        sap_telemetry::spec::DB_CLIENT_OPERATION_DURATION,
        &[
            ("db.system", "postgresql"),
            ("db.operation.name", operation),
            ("status", status),
        ],
        duration,
    );
    if result.is_ok() {
        span.end(sap_telemetry::SpanStatus::Ok);
    } else {
        span.add_attribute("error.type", "database");
        span.end(sap_telemetry::SpanStatus::Error);
    }
    result
}

impl Store {
    /// Connects to Postgres and applies embedded migrations.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn connect(database_url: &str) -> Result<Self, StoreError> {
        let webhook_key = webhooks::encryption_key_from_environment()?;
        let email_key = email::encryption_key_from_environment()?;
        Self::connect_with_keys(database_url, webhook_key, email_key).await
    }

    /// Connects with an explicit key for encrypting webhook signing secrets.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn connect_with_webhook_key(
        database_url: &str,
        webhook_key: Option<[u8; 32]>,
    ) -> Result<Self, StoreError> {
        let email_key = email::encryption_key_from_environment()?;
        Self::connect_with_keys(database_url, webhook_key, email_key).await
    }

    /// Connects with explicit keys for webhook and email encryption.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn connect_with_keys(
        database_url: &str,
        webhook_key: Option<[u8; 32]>,
        email_key: Option<[u8; 32]>,
    ) -> Result<Self, StoreError> {
        let pool = PgPool::connect(database_url).await?;
        sqlx::migrate!("./migrations").run(&pool).await?;
        Ok(Self {
            pool,
            webhook_key,
            email_key,
        })
    }

    /// Connects to Postgres without applying migrations.
    ///
    /// Used when a separate migration job has already migrated the schema; `sqlx`
    /// still serializes normal [`Store::connect`] migrations with a Postgres
    /// advisory lock, so any number of processes can safely migrate concurrently.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn connect_without_migrations(database_url: &str) -> Result<Self, StoreError> {
        let webhook_key = webhooks::encryption_key_from_environment()?;
        let email_key = email::encryption_key_from_environment()?;
        let pool = PgPool::connect(database_url).await?;
        Ok(Self {
            pool,
            webhook_key,
            email_key,
        })
    }

    /// Returns the connection pool for queries owned by other modules.
    #[must_use]
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Records immutable audio metadata owned by an app.
    pub async fn create_audio(
        &self,
        owner: ResourceOwner,
        audio: &AudioObject,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO audio_objects \
             (id, destination, object_key, media_type, size_bytes, tenant_id, app_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(audio.id.0)
        .bind(&audio.destination)
        .bind(&audio.object_key)
        .bind(&audio.media_type)
        .bind(audio.size_bytes)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Records immutable audio metadata linked to a recording session.
    pub async fn create_audio_linked(
        &self,
        owner: ResourceOwner,
        audio: &AudioObject,
        session_id: SessionId,
    ) -> Result<(), StoreError> {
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
            "INSERT INTO audio_objects \
             (id, destination, object_key, media_type, size_bytes, session_id, \
              tenant_id, app_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(audio.id.0)
        .bind(&audio.destination)
        .bind(&audio.object_key)
        .bind(&audio.media_type)
        .bind(audio.size_bytes)
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Returns metadata for an audio object.
    pub async fn get_audio(
        &self,
        owner: ResourceOwner,
        audio_id: AudioObjectId,
    ) -> Result<Option<AudioObject>, StoreError> {
        let row = sqlx::query(
            "SELECT id, destination, object_key, media_type, size_bytes \
             FROM audio_objects WHERE id = $1 AND tenant_id = $2 AND app_id = $3",
        )
        .bind(audio_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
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

    /// Creates a job in the default queue and priority.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn create_job(
        &self,
        owner: ResourceOwner,
        audio_id: AudioObjectId,
        policy: Value,
    ) -> Result<JobId, StoreError> {
        self.create_job_in(owner, audio_id, policy, "default", 0)
            .await
    }

    /// Creates a job and its first pending work item in a queue/priority class.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn create_job_in(
        &self,
        owner: ResourceOwner,
        audio_id: AudioObjectId,
        policy: Value,
        queue: &str,
        priority: i16,
    ) -> Result<JobId, StoreError> {
        trace_db("create_job", async move {
            let mut tx = self.pool.begin().await?;
            let job_id =
                create_job_in_tx(&mut tx, owner, audio_id, policy, queue, priority).await?;
            tx.commit().await?;
            Ok(job_id)
        })
        .await
    }

    /// Returns the session linked to a job, when the job belongs to a session.
    pub async fn get_job_session_id(
        &self,
        owner: ResourceOwner,
        job_id: JobId,
    ) -> Result<Option<SessionId>, StoreError> {
        let id = sqlx::query_scalar::<_, Option<Uuid>>(
            "SELECT session_id FROM jobs \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3",
        )
        .bind(job_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&self.pool)
        .await?;
        Ok(id.flatten().map(SessionId))
    }

    /// Returns a job with its current result or latest error.
    pub async fn get_job(
        &self,
        owner: ResourceOwner,
        job_id: JobId,
    ) -> Result<Option<JobSnapshot>, StoreError> {
        trace_db("get_job", async move {
            let row = sqlx::query(
                "SELECT j.id, j.audio_id, j.policy, j.status, w.result, w.last_error \
             FROM jobs j \
             LEFT JOIN LATERAL ( \
                 SELECT result, last_error FROM work_items \
                 WHERE job_id = j.id ORDER BY created_at DESC LIMIT 1 \
             ) w ON true \
             WHERE j.id = $1 AND j.tenant_id = $2 AND j.app_id = $3",
            )
            .bind(job_id.0)
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_optional(&self.pool)
            .await?;
            let Some(row) = row else {
                return Ok(None);
            };
            let status_text: String = row.try_get("status")?;
            let job_id = JobId(row.try_get("id")?);
            let transcript: Option<Value> = sqlx::query_scalar(
                "SELECT content FROM transcripts WHERE job_id = $1 AND status = 'final' \
               AND tenant_id = $2 AND app_id = $3 \
             ORDER BY created_at DESC, id DESC LIMIT 1",
            )
            .bind(job_id.0)
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_optional(&self.pool)
            .await?;
            Ok(Some(JobSnapshot {
                job: sap_domain::Job {
                    id: job_id,
                    audio_id: AudioObjectId(row.try_get("audio_id")?),
                    policy: row.try_get("policy")?,
                    status: parse_job_status(&status_text)?,
                },
                result: transcript.or(row.try_get("result")?),
                last_error: row.try_get("last_error")?,
            }))
        })
        .await
    }

    /// Associates a job with its active concurrency reservation.
    pub async fn set_job_quota_reservation(
        &self,
        owner: ResourceOwner,
        job_id: JobId,
        reservation_id: Uuid,
    ) -> Result<(), StoreError> {
        let result = sqlx::query(
            "UPDATE jobs SET quota_reservation_id = $3 \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $4",
        )
        .bind(job_id.0)
        .bind(owner.tenant_id.0)
        .bind(reservation_id)
        .bind(owner.app_id.0)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() != 1 {
            return Err(StoreError::NotFound("job not found".into()));
        }
        Ok(())
    }

    /// Associates a live session with its active concurrency reservation.
    pub async fn set_session_quota_reservation(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        reservation_id: Uuid,
    ) -> Result<(), StoreError> {
        let result = sqlx::query(
            "UPDATE sessions SET quota_reservation_id = $3 \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $4",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(reservation_id)
        .bind(owner.app_id.0)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() != 1 {
            return Err(StoreError::NotFound("session not found".into()));
        }
        Ok(())
    }

    /// Returns a job's active concurrency reservation, when present.
    pub async fn job_quota_reservation(&self, job_id: JobId) -> Result<Option<Uuid>, StoreError> {
        let id = sqlx::query_scalar::<_, Option<Uuid>>(
            "SELECT quota_reservation_id FROM jobs WHERE id = $1",
        )
        .bind(job_id.0)
        .fetch_optional(&self.pool)
        .await?;
        Ok(id.flatten())
    }

    async fn release_job_quota(&self, job_id: Uuid) -> Result<(), StoreError> {
        if let Some(id) = sqlx::query_scalar::<_, Option<Uuid>>(
            "SELECT quota_reservation_id FROM jobs WHERE id = $1",
        )
        .bind(job_id)
        .fetch_optional(&self.pool)
        .await?
        .flatten()
        {
            let still_active = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM jobs \
                 WHERE quota_reservation_id = $1 AND id <> $2 \
                   AND status IN ('queued', 'running'))",
            )
            .bind(id)
            .bind(job_id)
            .fetch_one(&self.pool)
            .await?;
            if !still_active {
                self.release_quota(id).await?;
            }
        }
        Ok(())
    }

    /// Sets a session's billing user reference when none was recorded.
    pub async fn set_session_user_ref(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        user_ref: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        let updated = sqlx::query(
            "UPDATE sessions SET user_ref = $3 \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $4 AND user_ref IS NULL",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(user_ref)
        .bind(owner.app_id.0)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if updated {
            sqlx::query(
                "UPDATE session_chunks SET user_ref = $3 \
                 WHERE session_id = $1 AND tenant_id = $2 AND app_id = $4",
            )
            .bind(session_id.0)
            .bind(owner.tenant_id.0)
            .bind(user_ref)
            .bind(owner.app_id.0)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE audio_objects SET user_ref = $3 \
                 WHERE session_id = $1 AND tenant_id = $2 AND app_id = $4",
            )
            .bind(session_id.0)
            .bind(owner.tenant_id.0)
            .bind(user_ref)
            .bind(owner.app_id.0)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE session_audio_cache SET user_ref = $3 \
                 WHERE session_id = $1 AND tenant_id = $2 AND app_id = $4",
            )
            .bind(session_id.0)
            .bind(owner.tenant_id.0)
            .bind(user_ref)
            .bind(owner.app_id.0)
            .execute(&mut *tx)
            .await?;
            let chunk_bytes: i64 = sqlx::query_scalar(
                "SELECT COALESCE(SUM(size_bytes), 0)::bigint FROM session_chunks \
                 WHERE session_id = $1 AND tenant_id = $2 AND app_id = $3",
            )
            .bind(session_id.0)
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_one(&mut *tx)
            .await?;
            let audio_bytes: i64 = sqlx::query_scalar(
                "SELECT COALESCE(SUM(size_bytes), 0)::bigint FROM audio_objects \
                 WHERE session_id = $1 AND tenant_id = $2 AND app_id = $3",
            )
            .bind(session_id.0)
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_one(&mut *tx)
            .await?;
            let cache_bytes: i64 = sqlx::query_scalar(
                "SELECT COALESCE(SUM(size_bytes), 0)::bigint FROM session_audio_cache \
                 WHERE session_id = $1 AND tenant_id = $2 AND app_id = $3",
            )
            .bind(session_id.0)
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_one(&mut *tx)
            .await?;
            let total = chunk_bytes
                .saturating_add(audio_bytes)
                .saturating_add(cache_bytes);
            if total > 0 {
                sqlx::query("SELECT account_user_stored_bytes($1, $2, $3, $4)")
                    .bind(owner.tenant_id.0)
                    .bind(owner.app_id.0)
                    .bind(user_ref)
                    .bind(total)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// Returns the caller/user reference associated with a session, when present.
    pub async fn session_user_ref(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
    ) -> Result<Option<String>, StoreError> {
        let value: Option<Option<String>> = sqlx::query_scalar(
            "SELECT user_ref FROM sessions \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&self.pool)
        .await?;
        Ok(value.flatten())
    }

    /// Returns the billing user reference associated with a job.
    pub async fn job_user_ref(&self, job_id: JobId) -> Result<Option<String>, StoreError> {
        Ok(
            sqlx::query_scalar::<_, Option<String>>("SELECT user_ref FROM jobs WHERE id = $1")
                .bind(job_id.0)
                .fetch_optional(&self.pool)
                .await?
                .flatten(),
        )
    }

    /// Releases a session's live concurrency reservation.
    pub async fn release_session_quota(&self, session_id: Uuid) -> Result<(), StoreError> {
        if let Some(id) = sqlx::query_scalar::<_, Option<Uuid>>(
            "SELECT quota_reservation_id FROM sessions WHERE id = $1",
        )
        .bind(session_id)
        .fetch_optional(&self.pool)
        .await?
        .flatten()
        {
            self.release_quota(id).await?;
        }
        Ok(())
    }

    /// Counts pending work items per queue for scaling signals and metrics.
    pub async fn work_queue_depths(
        &self,
    ) -> Result<std::collections::BTreeMap<String, i64>, StoreError> {
        self.work_queue_counts("status = 'pending'").await
    }

    /// Counts pending and leased work items per queue so scaling never drops active work.
    pub async fn work_queue_outstanding_depths(
        &self,
    ) -> Result<std::collections::BTreeMap<String, i64>, StoreError> {
        self.work_queue_counts("status IN ('pending', 'leased')")
            .await
    }

    async fn work_queue_counts(
        &self,
        filter: &str,
    ) -> Result<std::collections::BTreeMap<String, i64>, StoreError> {
        let sql = if filter.contains("leased") {
            "SELECT queue, count(*) AS depth FROM work_items \
             WHERE status IN ('pending', 'leased') GROUP BY queue ORDER BY queue"
        } else {
            "SELECT queue, count(*) AS depth FROM work_items \
             WHERE status = 'pending' GROUP BY queue ORDER BY queue"
        };
        let rows = sqlx::query(sql).fetch_all(&self.pool).await?;
        let mut depths = std::collections::BTreeMap::new();
        for row in rows {
            depths.insert(row.try_get("queue")?, row.try_get("depth")?);
        }
        Ok(depths)
    }

    /// Claims one available or expired work item from the default queue.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn claim(
        &self,
        worker: &str,
        kinds: &[WorkKind],
        lease: Duration,
    ) -> Result<Option<Claim>, StoreError> {
        self.claim_from(
            worker,
            kinds,
            &[
                QUEUE_RECORDINGS.to_owned(),
                QUEUE_LIVE_FINAL.to_owned(),
                "default".to_owned(),
            ],
            lease,
        )
        .await
    }

    /// Claims the highest-priority available work item from configured queues.
    #[tracing::instrument(level = "debug", skip_all, fields(worker, kinds = kinds.len(), queues = queues.len()))]
    pub async fn claim_from(
        &self,
        worker: &str,
        kinds: &[WorkKind],
        queues: &[String],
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
                 SELECT w.id FROM work_items w \
                 JOIN tenants t ON t.id = w.tenant_id AND t.state = 'active' \
                 JOIN jobs j ON j.id = w.job_id \
                 LEFT JOIN sessions s ON s.id = j.session_id \
                 WHERE ((w.status = 'pending' AND w.available_at <= now()) \
                     OR (w.status = 'leased' AND w.lease_expires_at <= now())) \
                   AND w.attempts < w.max_attempts AND w.kind = ANY($1) AND w.queue = ANY($4) \
                   AND NOT EXISTS (SELECT 1 FROM privacy_jobs p \
                       WHERE p.tenant_id = w.tenant_id AND p.app_id = w.app_id \
                         AND p.kind = 'deletion' AND p.status IN ('pending', 'running') \
                         AND p.user_ref = COALESCE(s.user_ref, j.user_ref)) \
                 ORDER BY (w.priority::bigint * 2000 + GREATEST(0, \
                     (EXTRACT(EPOCH FROM (now() - w.available_at)) * 1000)::bigint) \
                     * (3 - w.priority::bigint)) DESC, \
                     w.available_at, w.created_at, w.id, w.priority DESC \
                 FOR UPDATE OF w SKIP LOCKED LIMIT 1 \
             ) \
             UPDATE work_items w \
             SET status = 'leased', lease_owner = $2, \
                 lease_expires_at = now() + ($3 * interval '1 millisecond'), \
                 fencing_token = fencing_token + 1, attempts = attempts + 1, \
                 updated_at = now() \
             FROM next WHERE w.id = next.id \
             RETURNING w.id, w.job_id, w.kind, w.input, w.fencing_token, w.attempts, \
                       w.tenant_id, w.app_id, w.queue, \
                       GREATEST(EXTRACT(EPOCH FROM (now() - w.created_at)), 0)::double precision \
                           AS queue_age_seconds, \
                       GREATEST(0, EXTRACT(EPOCH FROM (now() - w.available_at)) * 1000)::bigint \
                           AS wait_ms",
        )
        .bind(&kind_names)
        .bind(worker)
        .bind(lease_ms)
        .bind(queues)
        .fetch_optional(&mut *tx)
        .await?;

        let Some(row) = row else {
            tx.commit().await?;
            return Ok(None);
        };

        let kind_text: String = row.try_get("kind")?;
        let kind = parse_kind(&kind_text)?;
        let trace_parent: Option<String> =
            sqlx::query_scalar("SELECT trace_parent FROM jobs WHERE id = $1")
                .bind(row.try_get::<Uuid, _>("job_id")?)
                .fetch_optional(&mut *tx)
                .await?
                .flatten();
        let queue_age_seconds: f64 = row.try_get("queue_age_seconds")?;
        let claim = Claim {
            work_id: WorkId(row.try_get("id")?),
            job_id: JobId(row.try_get("job_id")?),
            kind,
            input: row.try_get("input")?,
            resource_owner: ResourceOwner {
                tenant_id: sap_domain::TenantId(row.try_get("tenant_id")?),
                app_id: sap_domain::AppId(row.try_get("app_id")?),
            },
            owner: worker.to_owned(),
            fencing_token: row.try_get("fencing_token")?,
            attempts: row.try_get("attempts")?,
            queue: row.try_get("queue")?,
            queue_age: Duration::from_secs_f64(queue_age_seconds.max(0.0)),
            wait: Duration::from_millis(
                u64::try_from(row.try_get::<i64, _>("wait_ms")?).unwrap_or(0),
            ),
            trace_parent,
        };
        let started = sqlx::query(
            "UPDATE jobs SET status = 'running', updated_at = now() \
             WHERE id = $1 AND status <> 'running' RETURNING 1",
        )
        .bind(claim.job_id.0)
        .fetch_optional(&mut *tx)
        .await?
        .is_some();
        if started {
            webhooks::emit_webhook_event_tx(
                &mut tx,
                claim.resource_owner,
                "job.started",
                serde_json::json!({"job_id": claim.job_id}),
            )
            .await?;
        }
        tx.commit().await?;
        Ok(Some(claim))
    }

    /// Extends a lease. Returns false if the caller no longer owns an active lease.
    #[tracing::instrument(level = "trace", skip_all, fields(work_id = %claim.work_id, job_id = %claim.job_id))]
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
    #[tracing::instrument(level = "debug", skip_all, fields(work_id = %claim.work_id, job_id = %claim.job_id))]
    pub async fn complete(&self, claim: &Claim, result: Value) -> Result<(), StoreError> {
        trace_db("complete", async move {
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
                webhooks::emit_webhook_event_tx(
                    &mut tx,
                    claim.resource_owner,
                    "job.succeeded",
                    serde_json::json!({"job_id": claim.job_id}),
                )
                .await?;
            }
            tx.commit().await?;
            self.release_job_quota(claim.job_id.0).await?;
            Ok(())
        })
        .await
    }

    /// Stores a canonical final transcript and completes the transcription work item.
    pub async fn complete_transcription(
        &self,
        claim: &Claim,
        transcript: &Transcript,
    ) -> Result<TranscriptId, StoreError> {
        self.complete_transcription_with_quota(claim, transcript, None)
            .await
    }

    /// Stores a transcript and settles processed-audio quota in the completion transaction.
    #[tracing::instrument(level = "debug", skip_all, fields(work_id = %claim.work_id, job_id = %claim.job_id))]
    pub async fn complete_transcription_with_quota(
        &self,
        claim: &Claim,
        transcript: &Transcript,
        processed_audio_quota: Option<(Uuid, i64)>,
    ) -> Result<TranscriptId, StoreError> {
        self.complete_transcription_with_usage(claim, transcript, processed_audio_quota, None)
            .await
    }

    /// Stores a transcript, settles processed-audio quota, and appends usage in one transaction.
    #[tracing::instrument(level = "debug", skip_all, fields(work_id = %claim.work_id, job_id = %claim.job_id))]
    pub async fn complete_transcription_with_usage(
        &self,
        claim: &Claim,
        transcript: &Transcript,
        processed_audio_quota: Option<(Uuid, i64)>,
        usage: Option<&NewUsageRecord>,
    ) -> Result<TranscriptId, StoreError> {
        let content = serde_json::to_value(transcript)
            .map_err(|error| StoreError::InvalidData(format!("invalid transcript: {error}")))?;
        let transcript_id = TranscriptId::new();
        let mut tx = self.pool.begin().await?;
        let job_session: Option<Uuid> =
            sqlx::query_scalar("SELECT session_id FROM jobs WHERE id = $1")
                .bind(claim.job_id.0)
                .fetch_optional(&mut *tx)
                .await?
                .flatten();
        if let Some(session_id) = job_session {
            sqlx::query("SELECT id FROM sessions WHERE id = $1 FOR UPDATE")
                .bind(session_id)
                .execute(&mut *tx)
                .await?;
        }
        let completed = sqlx::query(
            "UPDATE work_items \
             SET status = 'succeeded', result = $1, lease_owner = NULL, \
                 lease_expires_at = NULL, last_error = NULL, updated_at = now() \
             WHERE id = $2 AND kind = 'transcribe' AND status = 'leased' \
               AND lease_owner = $3 AND fencing_token = $4 AND lease_expires_at > now()",
        )
        .bind(serde_json::json!({"transcript_id": transcript_id}))
        .bind(claim.work_id.0)
        .bind(&claim.owner)
        .bind(claim.fencing_token)
        .execute(&mut *tx)
        .await?;
        if completed.rows_affected() != 1 {
            return Err(StoreError::LeaseLost);
        }
        sqlx::query(
            "UPDATE transcripts SET status = 'superseded', updated_at = now() \
             WHERE job_id = $1 AND status = 'final'",
        )
        .bind(claim.job_id.0)
        .execute(&mut *tx)
        .await?;
        let stream_id = claim.input.get("stream_id").and_then(Value::as_i64);
        let channel_index = claim.input.get("channel_index").and_then(Value::as_i64);
        sqlx::query(
            "UPDATE transcripts SET status = 'superseded', updated_at = now() \
             WHERE status = 'final' AND job_id <> $1 \
               AND session_id = (SELECT session_id FROM jobs WHERE id = $1) \
               AND stream_id IS NOT DISTINCT FROM $2 \
               AND channel_index IS NOT DISTINCT FROM $3",
        )
        .bind(claim.job_id.0)
        .bind(stream_id)
        .bind(channel_index)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO transcripts \
             (id, job_id, session_id, audio_id, status, content, stream_id, channel_index, \
              tenant_id, app_id) \
             SELECT $1, j.id, j.session_id, j.audio_id, $2, $3, $5, $6, j.tenant_id, j.app_id \
             FROM jobs j WHERE j.id = $4",
        )
        .bind(transcript_id.0)
        .bind(transcript.status.as_str())
        .bind(&content)
        .bind(claim.job_id.0)
        .bind(stream_id)
        .bind(channel_index)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE transcripts t SET status = 'superseded', updated_at = now() \
             FROM jobs j WHERE j.id = $1 AND t.session_id = j.session_id \
             AND t.status = 'provisional'",
        )
        .bind(claim.job_id.0)
        .execute(&mut *tx)
        .await?;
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
            webhooks::emit_webhook_event_tx(
                &mut tx,
                claim.resource_owner,
                "job.succeeded",
                serde_json::json!({"job_id": claim.job_id}),
            )
            .await?;
        }
        let defer_transcript = transcript.status == sap_domain::TranscriptStatus::Final
            && if let Some(session_id) = job_session {
                recordings::track_transcript_deferred_for_echo_tx(
                    &mut tx,
                    claim.resource_owner,
                    SessionId(session_id),
                    stream_id,
                    channel_index,
                )
                .await?
            } else {
                false
            };
        if transcript.status == sap_domain::TranscriptStatus::Final && !defer_transcript {
            webhooks::emit_webhook_event_tx(
                &mut tx,
                claim.resource_owner,
                "transcript.ready",
                serde_json::json!({"transcript_id": transcript_id, "job_id": claim.job_id}),
            )
            .await?;
        }
        if transcript.status != sap_domain::TranscriptStatus::Final || !defer_transcript {
            sqlx::query(
                "INSERT INTO recording_events \
                 (recording_id, event_type, payload, tenant_id, app_id) \
                 SELECT r.id, 'transcript', jsonb_build_object( \
                     'status', $2::text, 'transcript', $3::jsonb, \
                     'stream_id', $4::bigint, 'channel_index', $5::bigint), \
                     r.tenant_id, r.app_id \
                 FROM recordings r JOIN jobs j ON j.session_id = r.session_id \
                 WHERE j.id = $1",
            )
            .bind(claim.job_id.0)
            .bind(transcript.status.as_str())
            .bind(&content)
            .bind(stream_id)
            .bind(channel_index)
            .execute(&mut *tx)
            .await?;
        }
        if let Some(session_id) = job_session {
            recordings::schedule_track_echo_if_ready_tx(
                &mut tx,
                claim.resource_owner,
                SessionId(session_id),
            )
            .await?;
        }
        emit_recording_status_event(&mut tx, claim.job_id.0).await?;
        if let Some((reservation_id, seconds)) = processed_audio_quota {
            quotas::settle_quota_in_tx(
                &mut tx,
                reservation_id,
                &[QuotaRequest {
                    dimension: "processed_audio_seconds_month".into(),
                    amount: seconds.max(0),
                }],
            )
            .await?;
        }
        if let Some(usage) = usage {
            ledger::append_usage_tx(&mut tx, usage).await?;
        }
        tx.commit().await?;
        self.release_job_quota(claim.job_id.0).await?;
        Ok(transcript_id)
    }

    /// Loads an intermediate stage result when its audio, policy, and model identity match.
    #[allow(clippy::too_many_arguments)]
    #[tracing::instrument(level = "debug", skip_all, fields(job_id = %claim.job_id, stage, stage_index))]
    pub async fn load_stage_result(
        &self,
        claim: &Claim,
        stage: &str,
        stage_index: i64,
        audio_id: AudioObjectId,
        audio: &Value,
        policy: &Value,
        models: &Value,
    ) -> Result<Option<Value>, StoreError> {
        if stage.is_empty() || stage.len() > 64 {
            return Err(StoreError::Validation("invalid stage name".into()));
        }
        if stage_index < 0 {
            return Err(StoreError::Validation(
                "stage index must not be negative".into(),
            ));
        }
        let result = sqlx::query_scalar::<_, Value>(
            "SELECT result FROM processing_stage_results \
             WHERE job_id = $1 AND stage = $2 AND stage_index = $3 \
               AND tenant_id = $4 AND app_id = $5 \
               AND audio_id = $6 AND audio = $7 AND policy = $8 AND models = $9",
        )
        .bind(claim.job_id.0)
        .bind(stage)
        .bind(stage_index)
        .bind(claim.resource_owner.tenant_id.0)
        .bind(claim.resource_owner.app_id.0)
        .bind(audio_id.0)
        .bind(audio)
        .bind(policy)
        .bind(models)
        .fetch_optional(&self.pool)
        .await?;
        Ok(result)
    }

    /// Saves an intermediate stage result while the claiming worker still holds its lease.
    #[allow(clippy::too_many_arguments)]
    #[tracing::instrument(level = "debug", skip_all, fields(job_id = %claim.job_id, stage, stage_index))]
    pub async fn save_stage_result(
        &self,
        claim: &Claim,
        stage: &str,
        stage_index: i64,
        audio_id: AudioObjectId,
        audio: &Value,
        policy: &Value,
        models: &Value,
        result: &Value,
    ) -> Result<(), StoreError> {
        if stage.is_empty() || stage.len() > 64 {
            return Err(StoreError::Validation("invalid stage name".into()));
        }
        if stage_index < 0 {
            return Err(StoreError::Validation(
                "stage index must not be negative".into(),
            ));
        }
        let mut tx = self.pool.begin().await?;
        let leased = sqlx::query(
            "SELECT 1 FROM work_items \
             WHERE id = $1 AND job_id = $2 AND tenant_id = $3 AND app_id = $4 \
               AND status = 'leased' AND lease_owner = $5 \
               AND fencing_token = $6 AND lease_expires_at > now() \
             FOR UPDATE",
        )
        .bind(claim.work_id.0)
        .bind(claim.job_id.0)
        .bind(claim.resource_owner.tenant_id.0)
        .bind(claim.resource_owner.app_id.0)
        .bind(&claim.owner)
        .bind(claim.fencing_token)
        .fetch_optional(&mut *tx)
        .await?;
        if leased.is_none() {
            return Err(StoreError::LeaseLost);
        }
        let job_audio = sqlx::query_scalar::<_, Option<Uuid>>(
            "SELECT audio_id FROM jobs \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3",
        )
        .bind(claim.job_id.0)
        .bind(claim.resource_owner.tenant_id.0)
        .bind(claim.resource_owner.app_id.0)
        .fetch_optional(&mut *tx)
        .await?;
        if job_audio.flatten() != Some(audio_id.0) {
            return Err(StoreError::Validation(
                "job audio does not match stage audio".into(),
            ));
        }
        sqlx::query(
            "INSERT INTO processing_stage_results \
             (job_id, stage, stage_index, audio_id, audio, policy, models, result, \
              fencing_token, tenant_id, app_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
             ON CONFLICT (job_id, stage, stage_index) DO UPDATE \
             SET audio_id = EXCLUDED.audio_id, audio = EXCLUDED.audio, \
                 policy = EXCLUDED.policy, models = EXCLUDED.models, \
                 result = EXCLUDED.result, fencing_token = EXCLUDED.fencing_token, \
                 updated_at = now()",
        )
        .bind(claim.job_id.0)
        .bind(stage)
        .bind(stage_index)
        .bind(audio_id.0)
        .bind(audio)
        .bind(policy)
        .bind(models)
        .bind(result)
        .bind(claim.fencing_token)
        .bind(claim.resource_owner.tenant_id.0)
        .bind(claim.resource_owner.app_id.0)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Records a failed attempt, either scheduling a retry or failing the work.
    #[tracing::instrument(level = "debug", skip_all, fields(work_id = %claim.work_id, job_id = %claim.job_id))]
    pub async fn fail(
        &self,
        claim: &Claim,
        error: &str,
        retry_after: Duration,
    ) -> Result<FailureOutcome, StoreError> {
        trace_db("fail", async move {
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
            let overhead = NewUsageRecord::new(
                claim.resource_owner,
                claim.kind.as_str(),
                sap_domain::usage_dimensions::ATTEMPTS,
                1.0,
                sap_domain::UsageQuality::Estimated,
            )
            .key(format!(
                "failed_attempt:{}:{}:attempts",
                claim.work_id.0, claim.attempts
            ))
            .job(claim.job_id.0)
            .stage(claim.kind.as_str(), claim.attempts)
            .machine(&claim.owner)
            .overhead(sap_domain::OverheadCause::FailedAttempt);
            ledger::append_usage_tx(&mut tx, &overhead).await?;
            if outcome == FailureOutcome::Failed
                && fail_job_if_inactive(&mut tx, claim.job_id.0).await?
            {
                webhooks::emit_webhook_event_tx(
                    &mut tx,
                    claim.resource_owner,
                    "job.failed",
                    serde_json::json!({"job_id": claim.job_id}),
                )
                .await?;
            }
            tx.commit().await?;
            if outcome == FailureOutcome::Failed {
                self.release_job_quota(claim.job_id.0).await?;
            }
            Ok(outcome)
        })
        .await
    }

    /// Releases a claimed work item back to pending without consuming an attempt.
    ///
    /// Returns `false` when the caller no longer owns an active lease.
    #[tracing::instrument(level = "debug", skip_all, fields(work_id = %claim.work_id, job_id = %claim.job_id))]
    pub async fn release(&self, claim: &Claim) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE work_items \
             SET status = 'pending', available_at = now(), lease_owner = NULL, \
                 lease_expires_at = NULL, attempts = GREATEST(attempts - 1, 0), \
                 updated_at = now() \
             WHERE id = $1 AND status = 'leased' AND lease_owner = $2 \
               AND fencing_token = $3 AND lease_expires_at > now()",
        )
        .bind(claim.work_id.0)
        .bind(&claim.owner)
        .bind(claim.fencing_token)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Creates an open session targeting a configured destination.
    pub async fn create_session(
        &self,
        owner: ResourceOwner,
        destination: &str,
        draft_mode: DraftMode,
        media_type: &str,
        policy: Value,
    ) -> Result<SessionId, StoreError> {
        self.create_session_with_relationships(
            owner,
            destination,
            draft_mode,
            media_type,
            policy,
            &[],
        )
        .await
    }

    /// Creates an open session with caller-declared track relationships.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_session_with_relationships(
        &self,
        owner: ResourceOwner,
        destination: &str,
        draft_mode: DraftMode,
        media_type: &str,
        policy: Value,
        track_relationships: &[TrackRelationship],
    ) -> Result<SessionId, StoreError> {
        let id = SessionId::new();
        let mut tx = self.pool.begin().await?;
        create_session_tx(
            &mut tx,
            owner,
            id,
            destination,
            draft_mode,
            media_type,
            policy,
            track_relationships,
        )
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Creates an open session and its live recording in one transaction.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_session_with_recording(
        &self,
        owner: ResourceOwner,
        destination: &str,
        draft_mode: DraftMode,
        media_type: &str,
        policy: Value,
        track_relationships: &[TrackRelationship],
    ) -> Result<(SessionId, sap_domain::RecordingId), StoreError> {
        let session_id = SessionId::new();
        let recording_id = sap_domain::RecordingId::new();
        let mut tx = self.pool.begin().await?;
        create_session_tx(
            &mut tx,
            owner,
            session_id,
            destination,
            draft_mode,
            media_type,
            policy,
            track_relationships,
        )
        .await?;
        recordings::create_recording_tx(
            &mut tx,
            owner,
            recording_id,
            session_id,
            sap_domain::RecordingSource::Live,
            None,
            None,
            None,
        )
        .await?;
        tx.commit().await?;
        Ok((session_id, recording_id))
    }

    /// Returns a durable session by identifier.
    pub async fn get_session(
        &self,
        owner: ResourceOwner,
        id: SessionId,
    ) -> Result<Option<SessionRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT id, destination, draft_mode, media_type, policy, status, final_job_id, \
                    track_relationships \
             FROM sessions WHERE id = $1 AND tenant_id = $2 AND app_id = $3",
        )
        .bind(id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let draft_mode: String = row.try_get("draft_mode")?;
        let status: String = row.try_get("status")?;
        Ok(Some(SessionRecord {
            id: SessionId(row.try_get("id")?),
            destination: row.try_get("destination")?,
            draft_mode: match draft_mode.as_str() {
                "server" => DraftMode::Server,
                "client" => DraftMode::Client,
                other => {
                    return Err(StoreError::InvalidData(format!(
                        "unknown draft mode: {other}"
                    )));
                }
            },
            policy: row.try_get("policy")?,
            status: match status.as_str() {
                "open" => SessionStatus::Open,
                "closed" => SessionStatus::Closed,
                other => {
                    return Err(StoreError::InvalidData(format!(
                        "unknown session status: {other}"
                    )));
                }
            },
            media_type: row.try_get("media_type")?,
            final_job_id: row.try_get::<Option<Uuid>, _>("final_job_id")?.map(JobId),
            track_relationships: {
                let value: Value = row.try_get("track_relationships")?;
                serde_json::from_value(value).map_err(|error| {
                    StoreError::InvalidData(format!("invalid track relationships: {error}"))
                })?
            },
        }))
    }

    /// Records a stored audio chunk. Returns false when the sequence was already recorded.
    #[allow(clippy::too_many_arguments)]
    #[tracing::instrument(level = "trace", skip_all, fields(session_id = %session_id))]
    pub async fn add_session_chunk(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        stream_id: u16,
        channel_index: u16,
        sequence_index: u64,
        object_key: &str,
        size_bytes: i64,
    ) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin().await?;
        let status = sqlx::query_scalar::<_, String>(
            "SELECT status FROM sessions \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3 FOR SHARE",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| StoreError::NotFound("session not found".into()))?;
        if status != "open" {
            return Err(StoreError::Validation("session is closed".into()));
        }
        let result = sqlx::query(
            "INSERT INTO session_chunks \
             (session_id, stream_id, channel_index, sequence_index, object_key, size_bytes, \
              tenant_id, app_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT DO NOTHING",
        )
        .bind(session_id.0)
        .bind(i32::from(stream_id))
        .bind(i32::from(channel_index))
        .bind(
            i64::try_from(sequence_index)
                .map_err(|_| StoreError::Validation("sequence too large".into()))?,
        )
        .bind(object_key)
        .bind(size_bytes)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    /// Records a stored audio chunk with a payload checksum.
    #[allow(clippy::too_many_arguments)]
    #[tracing::instrument(level = "debug", skip_all, fields(session_id = %session_id))]
    pub async fn add_session_chunk_checked(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        stream_id: u16,
        channel_index: u16,
        sequence_index: u64,
        object_key: &str,
        size_bytes: i64,
        checksum_sha256: Option<&str>,
    ) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin().await?;
        let status = sqlx::query_scalar::<_, String>(
            "SELECT status FROM sessions \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3 FOR SHARE",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| StoreError::NotFound("session not found".into()))?;
        if status != "open" {
            return Err(StoreError::Validation("session is closed".into()));
        }
        let result = sqlx::query(
            "INSERT INTO session_chunks \
             (session_id, stream_id, channel_index, sequence_index, object_key, size_bytes, \
              checksum_sha256, tenant_id, app_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) ON CONFLICT DO NOTHING",
        )
        .bind(session_id.0)
        .bind(i32::from(stream_id))
        .bind(i32::from(channel_index))
        .bind(
            i64::try_from(sequence_index)
                .map_err(|_| StoreError::Validation("sequence too large".into()))?,
        )
        .bind(object_key)
        .bind(size_bytes)
        .bind(checksum_sha256)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    /// Returns one stored chunk when present.
    pub async fn get_session_chunk(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        stream_id: u16,
        channel_index: u16,
        sequence_index: u64,
    ) -> Result<Option<SessionChunk>, StoreError> {
        let sequence = i64::try_from(sequence_index)
            .map_err(|_| StoreError::Validation("sequence too large".into()))?;
        let row = sqlx::query(
            "SELECT stream_id, channel_index, sequence_index, object_key, size_bytes, checksum_sha256 \
             FROM session_chunks WHERE session_id = $1 AND stream_id = $2 \
               AND channel_index = $3 AND sequence_index = $4 \
               AND tenant_id = $5 AND app_id = $6",
        )
        .bind(session_id.0)
        .bind(i32::from(stream_id))
        .bind(i32::from(channel_index))
        .bind(sequence)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            Ok(SessionChunk {
                stream_id: u16::try_from(row.try_get::<i32, _>("stream_id")?)
                    .map_err(|_| StoreError::InvalidData("invalid stream id".into()))?,
                channel_index: u16::try_from(row.try_get::<i32, _>("channel_index")?)
                    .map_err(|_| StoreError::InvalidData("invalid channel".into()))?,
                sequence_index: u64::try_from(row.try_get::<i64, _>("sequence_index")?)
                    .map_err(|_| StoreError::InvalidData("invalid sequence".into()))?,
                object_key: row.try_get("object_key")?,
                size_bytes: row.try_get("size_bytes")?,
                checksum_sha256: row.try_get("checksum_sha256")?,
            })
        })
        .transpose()
    }

    /// Returns whether a chunk sequence has already been recorded.
    pub async fn has_session_chunk(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        stream_id: u16,
        channel_index: u16,
        sequence_index: u64,
    ) -> Result<bool, StoreError> {
        let sequence = i64::try_from(sequence_index)
            .map_err(|_| StoreError::Validation("sequence too large".into()))?;
        let exists = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM session_chunks WHERE session_id = $1 \
             AND stream_id = $2 AND channel_index = $3 AND sequence_index = $4 \
             AND tenant_id = $5 AND app_id = $6)",
        )
        .bind(session_id.0)
        .bind(i32::from(stream_id))
        .bind(i32::from(channel_index))
        .bind(sequence)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_one(&self.pool)
        .await?;
        Ok(exists)
    }

    /// Stores a provisional transcript from live processing, superseding the previous one.
    pub async fn publish_provisional_transcript(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        transcript: &Transcript,
    ) -> Result<TranscriptId, StoreError> {
        self.publish_provisional_transcript_scoped(owner, session_id, None, None, transcript, None)
            .await
    }

    /// Stores a per-stream/channel provisional transcript and processed sample count.
    ///
    /// Only the previous provisional transcript for the same stream/channel is
    /// superseded, so independent live tracks do not overwrite each other.
    pub async fn publish_provisional_transcript_track(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        stream_id: u16,
        channel_index: u16,
        processed_samples: u64,
        transcript: &Transcript,
    ) -> Result<TranscriptId, StoreError> {
        self.publish_provisional_transcript_track_with_usage(
            owner,
            session_id,
            stream_id,
            channel_index,
            processed_samples,
            transcript,
            None,
        )
        .await
    }

    /// Stores a provisional track transcript and its live-preview usage atomically.
    #[allow(clippy::too_many_arguments)]
    pub async fn publish_provisional_transcript_track_with_usage(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        stream_id: u16,
        channel_index: u16,
        processed_samples: u64,
        transcript: &Transcript,
        usage: Option<&NewUsageRecord>,
    ) -> Result<TranscriptId, StoreError> {
        let processed = i64::try_from(processed_samples)
            .map_err(|_| StoreError::Validation("processed samples too large".into()))?;
        self.publish_provisional_transcript_scoped(
            owner,
            session_id,
            Some((stream_id, channel_index)),
            Some(processed),
            transcript,
            usage,
        )
        .await
    }

    async fn publish_provisional_transcript_scoped(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        track: Option<(u16, u16)>,
        processed_samples: Option<i64>,
        transcript: &Transcript,
        usage: Option<&NewUsageRecord>,
    ) -> Result<TranscriptId, StoreError> {
        let content = serde_json::to_value(transcript)
            .map_err(|error| StoreError::InvalidData(format!("invalid transcript: {error}")))?;
        let (stream_id, channel_index) = match track {
            Some((stream_id, channel_index)) => {
                (Some(i32::from(stream_id)), Some(i32::from(channel_index)))
            }
            None => (None, None),
        };
        let mut tx = self.pool.begin().await?;
        let status: String = sqlx::query_scalar(
            "SELECT status FROM sessions \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3 FOR SHARE",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| StoreError::NotFound("session not found".into()))?;
        if status != "open" {
            return Err(StoreError::Validation("session is closed".into()));
        }
        sqlx::query(
            "UPDATE transcripts SET status = 'superseded', updated_at = now() \
             WHERE session_id = $1 AND status = 'provisional' AND job_id IS NULL \
               AND COALESCE(stream_id, 0) = COALESCE($2, 0) \
               AND COALESCE(channel_index, 0) = COALESCE($3, 0)",
        )
        .bind(session_id.0)
        .bind(stream_id)
        .bind(channel_index)
        .execute(&mut *tx)
        .await?;
        let id = TranscriptId::new();
        sqlx::query(
            "INSERT INTO transcripts \
             (id, session_id, status, content, tenant_id, app_id, \
              stream_id, channel_index, processed_samples) \
             VALUES ($1, $2, 'provisional', $3, $4, $5, $6, $7, $8)",
        )
        .bind(id.0)
        .bind(session_id.0)
        .bind(&content)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(stream_id)
        .bind(channel_index)
        .bind(processed_samples)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO recording_events \
             (recording_id, event_type, payload, tenant_id, app_id) \
             SELECT r.id, 'transcript', jsonb_build_object( \
                 'status', 'provisional', 'transcript', $2::jsonb, \
                 'stream_id', $3::int, 'channel_index', $4::int), \
                 r.tenant_id, r.app_id \
             FROM recordings r WHERE r.session_id = $1",
        )
        .bind(session_id.0)
        .bind(&content)
        .bind(stream_id)
        .bind(channel_index)
        .execute(&mut *tx)
        .await?;
        if let Some(usage) = usage {
            ledger::append_usage_tx(&mut tx, usage).await?;
        }
        tx.commit().await?;
        Ok(id)
    }

    /// Returns the latest provisional transcript for an open session.
    pub async fn get_session_provisional_transcript(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
    ) -> Result<Option<Transcript>, StoreError> {
        let content: Option<Value> = sqlx::query_scalar(
            "SELECT content FROM transcripts WHERE session_id = $1 \
             AND status = 'provisional' AND tenant_id = $2 AND app_id = $3 \
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&self.pool)
        .await?;
        content
            .map(|value| {
                serde_json::from_value(value).map_err(|error| {
                    StoreError::InvalidData(format!("invalid transcript: {error}"))
                })
            })
            .transpose()
    }

    /// Returns the latest provisional transcript for each live track.
    pub async fn get_session_provisional_transcripts(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
    ) -> Result<Vec<SessionProvisionalTranscript>, StoreError> {
        let rows = sqlx::query(
            "SELECT DISTINCT ON (COALESCE(stream_id, 0), COALESCE(channel_index, 0)) \
                 content, COALESCE(stream_id, 0) AS stream_id, \
                 COALESCE(channel_index, 0) AS channel_index, processed_samples \
             FROM transcripts WHERE session_id = $1 \
               AND status = 'provisional' AND job_id IS NULL \
               AND tenant_id = $2 AND app_id = $3 \
             ORDER BY COALESCE(stream_id, 0), COALESCE(channel_index, 0), \
                      created_at DESC, id DESC",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                let content: Value = row.try_get("content")?;
                let transcript = serde_json::from_value(content).map_err(|error| {
                    StoreError::InvalidData(format!("invalid transcript: {error}"))
                })?;
                let processed_samples = row
                    .try_get::<Option<i64>, _>("processed_samples")?
                    .and_then(|value| u64::try_from(value).ok());
                Ok(SessionProvisionalTranscript {
                    stream_id: row
                        .try_get::<Option<i32>, _>("stream_id")?
                        .and_then(|value| u16::try_from(value).ok()),
                    channel_index: row
                        .try_get::<Option<i32>, _>("channel_index")?
                        .and_then(|value| u16::try_from(value).ok()),
                    processed_samples,
                    transcript,
                })
            })
            .collect()
    }

    /// Returns final transcripts for a session grouped by stream/channel.
    pub async fn get_session_transcripts(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
    ) -> Result<Vec<SessionTranscript>, StoreError> {
        let rows = sqlx::query(
            "SELECT t.content, t.stream_id, t.channel_index FROM transcripts t \
             JOIN jobs j ON j.id = t.job_id \
             WHERE j.session_id = $1 AND t.status = 'final' \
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
                let transcript = serde_json::from_value(content).map_err(|error| {
                    StoreError::InvalidData(format!("invalid transcript: {error}"))
                })?;
                Ok(SessionTranscript {
                    stream_id: row
                        .try_get::<Option<i32>, _>("stream_id")?
                        .and_then(|value| u16::try_from(value).ok()),
                    channel_index: row
                        .try_get::<Option<i32>, _>("channel_index")?
                        .and_then(|value| u16::try_from(value).ok()),
                    transcript,
                })
            })
            .collect()
    }

    /// Returns the first final transcript produced by a session's job.
    pub async fn get_session_transcript(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
    ) -> Result<Option<Transcript>, StoreError> {
        Ok(self
            .get_session_transcripts(owner, session_id)
            .await?
            .into_iter()
            .next()
            .map(|entry| entry.transcript))
    }

    /// Deletes assembled chunk metadata and returns their object keys for cleanup.
    pub async fn delete_session_chunks(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        stream_id: u16,
        channel_index: u16,
    ) -> Result<Vec<String>, StoreError> {
        let keys = sqlx::query_scalar::<_, String>(
            "DELETE FROM session_chunks WHERE session_id = $1 AND stream_id = $2 \
             AND channel_index = $3 AND tenant_id = $4 AND app_id = $5 RETURNING object_key",
        )
        .bind(session_id.0)
        .bind(i32::from(stream_id))
        .bind(i32::from(channel_index))
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_all(&self.pool)
        .await?;
        Ok(keys)
    }

    /// Records an untrusted client draft when the session opted into client drafts.
    pub async fn add_draft(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        draft: &DraftAnnotation,
    ) -> Result<(), StoreError> {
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
        sqlx::query(
            "INSERT INTO session_drafts \
             (id, session_id, stream_id, channel_index, start_ms, end_ms, text, tenant_id, app_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(Uuid::now_v7())
        .bind(session_id.0)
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
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Lists chunks in replay order.
    pub async fn list_session_chunks(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
    ) -> Result<Vec<SessionChunk>, StoreError> {
        let rows = sqlx::query(
            "SELECT stream_id, channel_index, sequence_index, object_key, size_bytes, checksum_sha256 \
             FROM session_chunks WHERE session_id = $1 \
               AND tenant_id = $2 AND app_id = $3 \
             ORDER BY stream_id, channel_index, sequence_index",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(SessionChunk {
                    stream_id: u16::try_from(row.try_get::<i32, _>("stream_id")?)
                        .map_err(|_| StoreError::InvalidData("invalid stream id".into()))?,
                    channel_index: u16::try_from(row.try_get::<i32, _>("channel_index")?)
                        .map_err(|_| StoreError::InvalidData("invalid channel".into()))?,
                    sequence_index: u64::try_from(row.try_get::<i64, _>("sequence_index")?)
                        .map_err(|_| StoreError::InvalidData("invalid sequence".into()))?,
                    object_key: row.try_get("object_key")?,
                    size_bytes: row.try_get("size_bytes")?,
                    checksum_sha256: row.try_get("checksum_sha256")?,
                })
            })
            .collect()
    }

    /// Records or updates a decoded 16 kHz PCM cache segment for a session track.
    #[allow(clippy::too_many_arguments)]
    #[tracing::instrument(level = "debug", skip_all, fields(session_id = %session_id))]
    pub async fn add_session_audio_cache_segment(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        stream_id: u16,
        channel_index: u16,
        start_sample: u64,
        end_sample: u64,
        object_key: &str,
        size_bytes: i64,
    ) -> Result<bool, StoreError> {
        if end_sample <= start_sample || size_bytes < 0 {
            return Err(StoreError::Validation(
                "invalid session audio cache segment".into(),
            ));
        }
        let start_sample = i64::try_from(start_sample)
            .map_err(|_| StoreError::Validation("cache start sample too large".into()))?;
        let end_sample = i64::try_from(end_sample)
            .map_err(|_| StoreError::Validation("cache end sample too large".into()))?;
        let mut tx = self.pool.begin().await?;
        let status = sqlx::query_scalar::<_, String>(
            "SELECT status FROM sessions \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3 FOR SHARE",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| StoreError::NotFound("session not found".into()))?;
        if status != "open" {
            return Err(StoreError::Validation("session is closed".into()));
        }
        let result = sqlx::query(
            "INSERT INTO session_audio_cache \
             (session_id, stream_id, channel_index, start_sample, end_sample, object_key, \
              size_bytes, tenant_id, app_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
             ON CONFLICT (session_id, stream_id, channel_index, start_sample) DO UPDATE \
             SET end_sample = EXCLUDED.end_sample, object_key = EXCLUDED.object_key, \
                 size_bytes = EXCLUDED.size_bytes",
        )
        .bind(session_id.0)
        .bind(i32::from(stream_id))
        .bind(i32::from(channel_index))
        .bind(start_sample)
        .bind(end_sample)
        .bind(object_key)
        .bind(size_bytes)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    /// Lists decoded audio cache segments for a session in track/sample order.
    pub async fn list_session_audio_cache(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
    ) -> Result<Vec<SessionAudioCacheSegment>, StoreError> {
        let rows = sqlx::query(
            "SELECT stream_id, channel_index, start_sample, end_sample, object_key, size_bytes \
             FROM session_audio_cache WHERE session_id = $1 \
               AND tenant_id = $2 AND app_id = $3 \
             ORDER BY stream_id, channel_index, start_sample",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(SessionAudioCacheSegment {
                    stream_id: u16::try_from(row.try_get::<i32, _>("stream_id")?)
                        .map_err(|_| StoreError::InvalidData("invalid stream id".into()))?,
                    channel_index: u16::try_from(row.try_get::<i32, _>("channel_index")?)
                        .map_err(|_| StoreError::InvalidData("invalid channel".into()))?,
                    start_sample: u64::try_from(row.try_get::<i64, _>("start_sample")?)
                        .map_err(|_| StoreError::InvalidData("invalid cache start".into()))?,
                    end_sample: u64::try_from(row.try_get::<i64, _>("end_sample")?)
                        .map_err(|_| StoreError::InvalidData("invalid cache end".into()))?,
                    object_key: row.try_get("object_key")?,
                    size_bytes: row.try_get("size_bytes")?,
                })
            })
            .collect()
    }

    /// Returns the latest cached PCM end sample for one session track, when present.
    pub async fn session_audio_cache_end(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        stream_id: u16,
        channel_index: u16,
    ) -> Result<Option<u64>, StoreError> {
        let value: Option<i64> = sqlx::query_scalar(
            "SELECT MAX(end_sample) FROM session_audio_cache \
             WHERE session_id = $1 AND stream_id = $2 AND channel_index = $3 \
               AND tenant_id = $4 AND app_id = $5",
        )
        .bind(session_id.0)
        .bind(i32::from(stream_id))
        .bind(i32::from(channel_index))
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_one(&self.pool)
        .await?;
        value
            .map(|value| {
                u64::try_from(value)
                    .map_err(|_| StoreError::InvalidData("invalid cache end".into()))
            })
            .transpose()
    }

    /// Lists cached PCM segments for one track overlapping a sample range.
    pub async fn list_session_audio_cache_range(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        stream_id: u16,
        channel_index: u16,
        start_sample: u64,
        end_sample: u64,
    ) -> Result<Vec<SessionAudioCacheSegment>, StoreError> {
        let start = i64::try_from(start_sample)
            .map_err(|_| StoreError::Validation("cache range start too large".into()))?;
        let end = i64::try_from(end_sample)
            .map_err(|_| StoreError::Validation("cache range end too large".into()))?;
        let rows = sqlx::query(
            "SELECT stream_id, channel_index, start_sample, end_sample, object_key, size_bytes \
             FROM session_audio_cache \
             WHERE session_id = $1 AND stream_id = $2 AND channel_index = $3 \
               AND end_sample > $4 AND start_sample < $5 \
               AND tenant_id = $6 AND app_id = $7 \
             ORDER BY start_sample",
        )
        .bind(session_id.0)
        .bind(i32::from(stream_id))
        .bind(i32::from(channel_index))
        .bind(start)
        .bind(end)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(SessionAudioCacheSegment {
                    stream_id: u16::try_from(row.try_get::<i32, _>("stream_id")?)
                        .map_err(|_| StoreError::InvalidData("invalid stream id".into()))?,
                    channel_index: u16::try_from(row.try_get::<i32, _>("channel_index")?)
                        .map_err(|_| StoreError::InvalidData("invalid channel".into()))?,
                    start_sample: u64::try_from(row.try_get::<i64, _>("start_sample")?)
                        .map_err(|_| StoreError::InvalidData("invalid cache start".into()))?,
                    end_sample: u64::try_from(row.try_get::<i64, _>("end_sample")?)
                        .map_err(|_| StoreError::InvalidData("invalid cache end".into()))?,
                    object_key: row.try_get("object_key")?,
                    size_bytes: row.try_get("size_bytes")?,
                })
            })
            .collect()
    }

    /// Returns every stream/channel track a session has audio, cache, or provisional state for.
    pub async fn session_track_keys(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
    ) -> Result<Vec<(u16, u16)>, StoreError> {
        let rows = sqlx::query(
            "SELECT DISTINCT stream_id, channel_index FROM ( \
                SELECT stream_id, channel_index FROM session_chunks \
                WHERE session_id = $1 AND tenant_id = $2 AND app_id = $3 \
                UNION \
                SELECT stream_id, channel_index FROM session_audio_cache \
                WHERE session_id = $1 AND tenant_id = $2 AND app_id = $3 \
                UNION \
                SELECT COALESCE(stream_id, 0)::integer AS stream_id, \
                       COALESCE(channel_index, 0)::integer AS channel_index \
                FROM transcripts \
                WHERE session_id = $1 AND tenant_id = $2 AND app_id = $3 \
                  AND status = 'provisional' AND job_id IS NULL \
            ) tracks ORDER BY stream_id, channel_index",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok((
                    u16::try_from(row.try_get::<i32, _>("stream_id")?)
                        .map_err(|_| StoreError::InvalidData("invalid stream id".into()))?,
                    u16::try_from(row.try_get::<i32, _>("channel_index")?)
                        .map_err(|_| StoreError::InvalidData("invalid channel".into()))?,
                ))
            })
            .collect()
    }

    /// Closes a session and schedules one assembly job per stream/channel with audio.
    pub async fn close_session(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
    ) -> Result<Vec<JobId>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT status, final_job_id, policy, user_ref FROM sessions \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3 FOR UPDATE",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| StoreError::NotFound("session not found".into()))?;
        let existing: Option<Uuid> = row.try_get("final_job_id")?;
        if let Some(job_id) = existing {
            let job_ids = session_job_ids(&mut tx, session_id).await?;
            tx.commit().await?;
            self.release_session_quota(session_id.0).await?;
            return Ok(if job_ids.is_empty() {
                vec![JobId(job_id)]
            } else {
                job_ids.into_iter().map(JobId).collect()
            });
        }
        let status: String = row.try_get("status")?;
        if status == "open" {
            close_session_input(&mut tx, owner, session_id).await?;
            webhooks::emit_webhook_event_tx(
                &mut tx,
                owner,
                "session.closed",
                serde_json::json!({"session_id": session_id}),
            )
            .await?;
        }
        let combos = session_combos_in_tx(&mut tx, owner, session_id).await?;
        if combos.is_empty() {
            tx.commit().await?;
            self.release_session_quota(session_id.0).await?;
            return Ok(Vec::new());
        }
        let session_user_ref: Option<String> = row.try_get("user_ref")?;
        let quota_reservation = Uuid::now_v7();
        quotas::reserve_quota_in_tx(
            &mut tx,
            quota_reservation,
            owner,
            session_user_ref.as_deref(),
            &[QuotaRequest {
                dimension: "concurrent_jobs".into(),
                amount: i64::try_from(combos.len()).unwrap_or(i64::MAX),
            }],
            86_400,
        )
        .await?;
        let policy: Value = row.try_get("policy")?;
        let job_ids = enqueue_session_assembly(
            &mut tx,
            owner,
            session_id,
            session_user_ref.as_deref(),
            Some(quota_reservation),
            &policy,
            &combos,
        )
        .await?;
        tx.commit().await?;
        self.release_session_quota(session_id.0).await?;
        Ok(job_ids)
    }

    /// Locks a session, runs `verify` against committed chunks, then closes it.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn finalize_session_with<F, Fut, E>(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        verify: F,
    ) -> Result<Vec<JobId>, E>
    where
        F: FnOnce(Vec<SessionChunk>) -> Fut,
        Fut: std::future::Future<Output = Result<Option<String>, E>>,
        E: From<StoreError>,
    {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|error| E::from(StoreError::from(error)))?;
        let row = sqlx::query(
            "SELECT status, final_job_id, policy, user_ref FROM sessions \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3 FOR UPDATE",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| E::from(StoreError::from(error)))?
        .ok_or_else(|| E::from(StoreError::NotFound("session not found".into())))?;
        let existing: Option<Uuid> = row
            .try_get("final_job_id")
            .map_err(|error| E::from(StoreError::from(error)))?;
        if let Some(job_id) = existing {
            let job_ids = session_job_ids(&mut tx, session_id)
                .await
                .map_err(E::from)?;
            tx.commit()
                .await
                .map_err(|error| E::from(StoreError::from(error)))?;
            self.release_session_quota(session_id.0)
                .await
                .map_err(E::from)?;
            return Ok(if job_ids.is_empty() {
                vec![JobId(job_id)]
            } else {
                job_ids.into_iter().map(JobId).collect()
            });
        }
        let status: String = row
            .try_get("status")
            .map_err(|error| E::from(StoreError::from(error)))?;
        let computed_checksum = if status == "open" {
            let chunks = session_chunks_in_tx(&mut tx, owner, session_id)
                .await
                .map_err(E::from)?;
            let checksum = verify(chunks).await?;
            close_session_input(&mut tx, owner, session_id)
                .await
                .map_err(E::from)?;
            checksum
        } else {
            None
        };
        if let Some(checksum) = computed_checksum {
            sqlx::query(
                "UPDATE recordings SET checksum_sha256 = $2, updated_at = now() \
                 WHERE session_id = $1 AND tenant_id = $3 AND app_id = $4 \
                   AND checksum_sha256 IS NULL",
            )
            .bind(session_id.0)
            .bind(checksum)
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .execute(&mut *tx)
            .await
            .map_err(|error| E::from(StoreError::from(error)))?;
        }
        let policy: Value = row
            .try_get("policy")
            .map_err(|error| E::from(StoreError::from(error)))?;
        let session_user_ref: Option<String> = row
            .try_get("user_ref")
            .map_err(|error| E::from(StoreError::from(error)))?;
        let combos = session_combos_in_tx(&mut tx, owner, session_id)
            .await
            .map_err(E::from)?;
        let job_ids = if combos.is_empty() {
            Vec::new()
        } else {
            let quota_reservation = Uuid::now_v7();
            quotas::reserve_quota_in_tx(
                &mut tx,
                quota_reservation,
                owner,
                session_user_ref.as_deref(),
                &[QuotaRequest {
                    dimension: "concurrent_jobs".into(),
                    amount: i64::try_from(combos.len()).unwrap_or(i64::MAX),
                }],
                86_400,
            )
            .await
            .map_err(E::from)?;
            enqueue_session_assembly(
                &mut tx,
                owner,
                session_id,
                session_user_ref.as_deref(),
                Some(quota_reservation),
                &policy,
                &combos,
            )
            .await
            .map_err(E::from)?
        };
        tx.commit()
            .await
            .map_err(|error| E::from(StoreError::from(error)))?;
        self.release_session_quota(session_id.0)
            .await
            .map_err(E::from)?;
        Ok(job_ids)
    }

    /// Records assembled audio, deletes staged track audio/cache, and schedules transcription.
    #[tracing::instrument(level = "debug", skip_all, fields(job_id = %claim.job_id))]
    pub async fn complete_assembly(
        &self,
        claim: &Claim,
        audio: &AudioObject,
    ) -> Result<AssemblyCompletion, StoreError> {
        self.complete_assembly_with_usage(claim, audio, None).await
    }

    /// Records assembled audio, schedules transcription, and appends usage atomically.
    #[tracing::instrument(level = "debug", skip_all, fields(job_id = %claim.job_id))]
    pub async fn complete_assembly_with_usage(
        &self,
        claim: &Claim,
        audio: &AudioObject,
        usage: Option<&NewUsageRecord>,
    ) -> Result<AssemblyCompletion, StoreError> {
        let mut tx = self.pool.begin().await?;
        let completed = sqlx::query(
            "UPDATE work_items \
             SET status = 'succeeded', result = $1, lease_owner = NULL, \
                 lease_expires_at = NULL, last_error = NULL, updated_at = now() \
             WHERE id = $2 AND kind = 'assemble_session' AND status = 'leased' \
               AND lease_owner = $3 AND fencing_token = $4 AND lease_expires_at > now()",
        )
        .bind(serde_json::json!({"audio_id": audio.id}))
        .bind(claim.work_id.0)
        .bind(&claim.owner)
        .bind(claim.fencing_token)
        .execute(&mut *tx)
        .await?;
        if completed.rows_affected() != 1 {
            return Err(StoreError::LeaseLost);
        }
        let stream_id = claim
            .input
            .get("stream_id")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let channel_index = claim
            .input
            .get("channel_index")
            .and_then(Value::as_i64)
            .unwrap_or(0);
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
        let mut deleted_object_keys = Vec::new();
        if let Some(session_id) = session_id {
            sqlx::query(
                "DELETE FROM session_chunks \
                 WHERE session_id = $1 AND stream_id = $2 AND channel_index = $3 \
                   AND tenant_id = $4 AND app_id = $5",
            )
            .bind(session_id)
            .bind(i32::try_from(stream_id).unwrap_or(i32::MAX))
            .bind(i32::try_from(channel_index).unwrap_or(i32::MAX))
            .bind(claim.resource_owner.tenant_id.0)
            .bind(claim.resource_owner.app_id.0)
            .execute(&mut *tx)
            .await?;
            deleted_object_keys = sqlx::query_scalar(
                "DELETE FROM session_audio_cache \
                 WHERE session_id = $1 AND stream_id = $2 AND channel_index = $3 \
                   AND tenant_id = $4 AND app_id = $5 RETURNING object_key",
            )
            .bind(session_id)
            .bind(i32::try_from(stream_id).unwrap_or(i32::MAX))
            .bind(i32::try_from(channel_index).unwrap_or(i32::MAX))
            .bind(claim.resource_owner.tenant_id.0)
            .bind(claim.resource_owner.app_id.0)
            .fetch_all(&mut *tx)
            .await?;
        }
        let audio_id: Uuid = sqlx::query_scalar(
            "INSERT INTO audio_objects \
             (id, destination, object_key, media_type, size_bytes, session_id, tenant_id, app_id) \
             SELECT $1, $2, $3, $4, $5, j.session_id, j.tenant_id, j.app_id \
             FROM jobs j WHERE j.id = $6 \
             ON CONFLICT (destination, object_key) DO UPDATE \
             SET size_bytes = EXCLUDED.size_bytes, media_type = EXCLUDED.media_type, \
                 session_id = COALESCE(audio_objects.session_id, EXCLUDED.session_id), \
                 user_ref = COALESCE(audio_objects.user_ref, EXCLUDED.user_ref) \
             WHERE audio_objects.tenant_id = EXCLUDED.tenant_id \
               AND audio_objects.app_id = EXCLUDED.app_id \
             RETURNING id",
        )
        .bind(audio.id.0)
        .bind(&audio.destination)
        .bind(&audio.object_key)
        .bind(&audio.media_type)
        .bind(audio.size_bytes)
        .bind(claim.job_id.0)
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE jobs SET audio_id = $1, status = 'running', updated_at = now() WHERE id = $2",
        )
        .bind(audio_id)
        .bind(claim.job_id.0)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO work_items \
             (id, job_id, kind, input, status, max_attempts, queue, priority, tenant_id, app_id) \
             SELECT $1, id, 'transcribe', \
                    policy || jsonb_build_object('stream_id', $3::bigint, 'channel_index', $4::bigint), \
                    'pending', 3, queue, priority, tenant_id, app_id \
             FROM jobs WHERE id = $2",
        )
        .bind(WorkId::new().0)
        .bind(claim.job_id.0)
        .bind(stream_id)
        .bind(channel_index)
        .execute(&mut *tx)
        .await?;
        emit_recording_status_event(&mut tx, claim.job_id.0).await?;
        if let Some(usage) = usage {
            ledger::append_usage_tx(&mut tx, usage).await?;
        }
        tx.commit().await?;
        Ok(AssemblyCompletion {
            audio_id: AudioObjectId(audio_id),
            deleted_object_keys,
        })
    }

    /// Deletes finished jobs older than `retention` and returns audio objects to remove.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn prune_finished_jobs(
        &self,
        retention: Duration,
    ) -> Result<PrunedObjects, StoreError> {
        self.prune_finished_jobs_scoped(retention, None).await
    }

    /// Prunes finished jobs older than `retention` for one tenant (or all when None).
    pub async fn prune_finished_jobs_for_tenant(
        &self,
        retention: Duration,
        tenant_id: TenantId,
    ) -> Result<PrunedObjects, StoreError> {
        self.prune_finished_jobs_scoped(retention, Some(tenant_id))
            .await
    }

    async fn prune_finished_jobs_scoped(
        &self,
        retention: Duration,
        tenant_id: Option<TenantId>,
    ) -> Result<PrunedObjects, StoreError> {
        let retention_ms = i64::try_from(retention.as_millis())
            .map_err(|_| StoreError::Validation("retention is too long".into()))?;
        let mut tx = self.pool.begin().await?;
        let rows = sqlx::query(
            "SELECT id, audio_id, session_id FROM jobs \
             WHERE status IN ('succeeded', 'failed') \
               AND updated_at < now() - ($1 * interval '1 millisecond') \
               AND ($2::uuid IS NULL OR tenant_id = $2) \
             FOR UPDATE",
        )
        .bind(retention_ms)
        .bind(tenant_id.map(|id| id.0))
        .fetch_all(&mut *tx)
        .await?;
        if rows.is_empty() {
            tx.commit().await?;
            return Ok(PrunedObjects::default());
        }
        let mut standalone_jobs: Vec<Uuid> = Vec::new();
        let mut standalone_audio: Vec<Uuid> = Vec::new();
        let mut session_jobs: HashMap<Uuid, Vec<(Uuid, Option<Uuid>)>> = HashMap::new();
        for row in rows {
            let job_id: Uuid = row.try_get("id")?;
            let audio_id: Option<Uuid> = row.try_get("audio_id")?;
            let session_id: Option<Uuid> = row.try_get("session_id")?;
            if let Some(session_id) = session_id {
                session_jobs
                    .entry(session_id)
                    .or_default()
                    .push((job_id, audio_id));
            } else {
                standalone_jobs.push(job_id);
                if let Some(audio_id) = audio_id {
                    standalone_audio.push(audio_id);
                }
            }
        }
        let mut objects = PrunedObjects::default();
        for (session_id, jobs) in session_jobs {
            let recording_id: Option<Uuid> =
                sqlx::query_scalar("SELECT id FROM recordings WHERE session_id = $1")
                    .bind(session_id)
                    .fetch_optional(&mut *tx)
                    .await?;
            if let Some(recording_id) = recording_id {
                let all_eligible: bool = sqlx::query_scalar(
                    "SELECT NOT EXISTS ( \
                        SELECT 1 FROM jobs WHERE session_id = $1 \
                        AND NOT (status IN ('succeeded', 'failed') \
                            AND updated_at < now() - ($2 * interval '1 millisecond')) \
                    )",
                )
                .bind(session_id)
                .bind(retention_ms)
                .fetch_one(&mut *tx)
                .await?;
                if all_eligible
                    && let Some((deletion, _)) =
                        recordings::delete_recording_in_tx(&mut tx, None, RecordingId(recording_id))
                            .await?
                {
                    objects.audio.extend(deletion.audio);
                    objects.chunk_keys.extend(deletion.chunk_keys);
                }
            } else {
                for (job_id, audio_id) in jobs {
                    standalone_jobs.push(job_id);
                    if let Some(audio_id) = audio_id {
                        standalone_audio.push(audio_id);
                    }
                }
            }
        }
        if !standalone_jobs.is_empty() {
            sqlx::query("DELETE FROM transcripts WHERE job_id = ANY($1)")
                .bind(&standalone_jobs)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM jobs WHERE id = ANY($1)")
                .bind(&standalone_jobs)
                .execute(&mut *tx)
                .await?;
            for audio_id in standalone_audio {
                let row = sqlx::query(
                    "DELETE FROM audio_objects a WHERE a.id = $1 \
                     AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.audio_id = a.id) \
                     AND NOT EXISTS (SELECT 1 FROM speaker_samples s WHERE s.audio_id = a.id) \
                     RETURNING a.id, a.destination, a.object_key, a.media_type, a.size_bytes",
                )
                .bind(audio_id)
                .fetch_optional(&mut *tx)
                .await?;
                if let Some(row) = row {
                    objects.audio.push(AudioObject {
                        id: AudioObjectId(row.try_get("id")?),
                        destination: row.try_get("destination")?,
                        object_key: row.try_get("object_key")?,
                        media_type: row.try_get("media_type")?,
                        size_bytes: row.try_get("size_bytes")?,
                    });
                }
            }
        }
        tx.commit().await?;
        Ok(objects)
    }

    /// Creates an active conversation linked to a session.
    pub async fn create_conversation(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
        config: Value,
    ) -> Result<ConversationId, StoreError> {
        let id = ConversationId::new();
        let mut tx = self.pool.begin().await?;
        create_conversation_tx(&mut tx, owner, id, session_id, config).await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Creates an active conversation and its session in one transaction.
    pub async fn create_session_with_conversation(
        &self,
        owner: ResourceOwner,
        destination: &str,
        media_type: &str,
        policy: Value,
        config: Value,
    ) -> Result<(SessionId, ConversationId), StoreError> {
        let session_id = SessionId::new();
        let conversation_id = ConversationId::new();
        let mut tx = self.pool.begin().await?;
        create_session_tx(
            &mut tx,
            owner,
            session_id,
            destination,
            DraftMode::Server,
            media_type,
            policy,
            &[],
        )
        .await?;
        create_conversation_tx(&mut tx, owner, conversation_id, session_id, config).await?;
        tx.commit().await?;
        Ok((session_id, conversation_id))
    }

    /// Returns a conversation by identifier.
    pub async fn get_conversation(
        &self,
        owner: ResourceOwner,
        id: ConversationId,
    ) -> Result<Option<ConversationRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT id, session_id, state, config FROM conversations \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3",
        )
        .bind(id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let state: String = row.try_get("state")?;
        Ok(Some(ConversationRecord {
            id: ConversationId(row.try_get("id")?),
            session_id: SessionId(row.try_get("session_id")?),
            state: match state.as_str() {
                "active" => ConversationState::Active,
                "stopped" => ConversationState::Stopped,
                other => {
                    return Err(StoreError::InvalidData(format!(
                        "unknown conversation state: {other}"
                    )));
                }
            },
            config: row.try_get("config")?,
        }))
    }

    /// Stops a conversation and closes its live session. Returns false when already stopped or missing.
    pub async fn stop_conversation(
        &self,
        owner: ResourceOwner,
        id: ConversationId,
    ) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin().await?;
        let session_id: Option<Uuid> = sqlx::query_scalar(
            "SELECT session_id FROM conversations \
             WHERE id = $1 AND state = 'active' AND tenant_id = $2 AND app_id = $3 \
             FOR UPDATE",
        )
        .bind(id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(session_id) = session_id else {
            tx.commit().await?;
            return Ok(false);
        };
        sqlx::query(
            "UPDATE conversations SET state = 'stopped', stopped_at = now() \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3",
        )
        .bind(id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(&mut *tx)
        .await?;
        let status: Option<String> = sqlx::query_scalar(
            "SELECT status FROM sessions \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3 FOR UPDATE",
        )
        .bind(session_id)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&mut *tx)
        .await?;
        if status.as_deref() == Some("open") {
            close_session_input(&mut tx, owner, SessionId(session_id)).await?;
        }
        tx.commit().await?;
        self.release_session_quota(session_id).await?;
        Ok(true)
    }

    /// Deletes a conversation and its session, releasing the session reservation.
    pub async fn delete_conversation(
        &self,
        owner: ResourceOwner,
        id: ConversationId,
    ) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin().await?;
        let session_id: Option<Uuid> = sqlx::query_scalar(
            "DELETE FROM conversations \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3 \
             RETURNING session_id",
        )
        .bind(id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(session_id) = session_id else {
            tx.commit().await?;
            return Ok(false);
        };
        let quota: Option<Uuid> = sqlx::query_scalar(
            "DELETE FROM sessions \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3 \
             RETURNING quota_reservation_id",
        )
        .bind(session_id)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&mut *tx)
        .await?
        .flatten();
        tx.commit().await?;
        if let Some(quota) = quota {
            self.release_quota(quota).await?;
        }
        Ok(true)
    }

    /// Deletes a session, releases its live reservation, and returns objects to remove.
    pub async fn delete_session(
        &self,
        owner: ResourceOwner,
        session_id: SessionId,
    ) -> Result<Option<SessionDeletion>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let destination: Option<String> = sqlx::query_scalar(
            "SELECT destination FROM sessions \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3 FOR UPDATE",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(destination) = destination else {
            tx.commit().await?;
            return Ok(None);
        };
        let mut object_keys: Vec<String> = sqlx::query_scalar(
            "SELECT object_key FROM session_chunks \
             WHERE session_id = $1 AND tenant_id = $2 AND app_id = $3",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_all(&mut *tx)
        .await?;
        let cache_keys: Vec<String> = sqlx::query_scalar(
            "SELECT object_key FROM session_audio_cache \
             WHERE session_id = $1 AND tenant_id = $2 AND app_id = $3",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_all(&mut *tx)
        .await?;
        object_keys.extend(cache_keys);
        let quota: Option<Uuid> = sqlx::query_scalar(
            "DELETE FROM sessions \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3 \
             RETURNING quota_reservation_id",
        )
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&mut *tx)
        .await?
        .flatten();
        tx.commit().await?;
        if let Some(quota) = quota {
            self.release_quota(quota).await?;
        }
        Ok(Some(SessionDeletion {
            destination,
            object_keys,
        }))
    }

    /// Deletes a TTS request owned by an app.
    pub async fn delete_tts_request(
        &self,
        owner: ResourceOwner,
        id: Uuid,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "DELETE FROM tts_requests \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3",
        )
        .bind(id)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Stores a completed conversation turn while the conversation is active.
    pub async fn add_turn(
        &self,
        owner: ResourceOwner,
        conversation_id: ConversationId,
        user_text: &str,
        assistant_text: &str,
    ) -> Result<TurnId, StoreError> {
        self.add_turn_with_usage(owner, conversation_id, user_text, assistant_text, None)
            .await
    }

    /// Stores a completed conversation turn and its usage record atomically.
    pub async fn add_turn_with_usage(
        &self,
        owner: ResourceOwner,
        conversation_id: ConversationId,
        user_text: &str,
        assistant_text: &str,
        usage: Option<NewUsageRecord>,
    ) -> Result<TurnId, StoreError> {
        let mut tx = self.pool.begin().await?;
        let id = add_turn_with_usage_tx(
            &mut tx,
            owner,
            conversation_id,
            user_text,
            assistant_text,
            usage,
        )
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Returns one turn belonging to a conversation.
    pub async fn get_turn(
        &self,
        owner: ResourceOwner,
        conversation_id: ConversationId,
        turn_id: TurnId,
    ) -> Result<Option<TurnRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT id, conversation_id, user_text, assistant_text \
             FROM conversation_turns \
             WHERE id = $1 AND conversation_id = $2 AND tenant_id = $3 AND app_id = $4",
        )
        .bind(turn_id.0)
        .bind(conversation_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(TurnRecord {
            id: TurnId(row.try_get("id")?),
            conversation_id: ConversationId(row.try_get("conversation_id")?),
            user_text: row.try_get("user_text")?,
            assistant_text: row.try_get("assistant_text")?,
        }))
    }

    /// Records a streaming TTS request before synthesis begins.
    pub async fn create_tts_request(
        &self,
        owner: ResourceOwner,
        id: Uuid,
    ) -> Result<(), StoreError> {
        self.create_tts_request_for_user(owner, id, None).await
    }

    /// Records a streaming TTS request attributed to an app-local user reference.
    pub async fn create_tts_request_for_user(
        &self,
        owner: ResourceOwner,
        id: Uuid,
        user_ref: Option<&str>,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO tts_requests (id, tenant_id, app_id, user_ref) VALUES ($1, $2, $3, $4)",
        )
        .bind(id)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Records the app-local user reference on a TTS request when none was set.
    pub async fn set_tts_request_user_ref(
        &self,
        owner: ResourceOwner,
        id: Uuid,
        user_ref: &str,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "UPDATE tts_requests SET user_ref = $4 \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3 AND user_ref IS NULL",
        )
        .bind(id)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Returns whether a TTS request belongs to the caller's app.
    pub async fn tts_request_owned(
        &self,
        owner: ResourceOwner,
        id: Uuid,
    ) -> Result<bool, StoreError> {
        let found = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM tts_requests \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3)",
        )
        .bind(id)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_one(&self.pool)
        .await?;
        Ok(found)
    }

    /// Requests cancellation of a streaming TTS request and broadcasts it via NOTIFY.
    pub async fn cancel_tts_request(
        &self,
        owner: ResourceOwner,
        id: Uuid,
    ) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin().await?;
        let found = sqlx::query_scalar::<_, bool>(
            "UPDATE tts_requests SET cancelled = true \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3 RETURNING true",
        )
        .bind(id)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&mut *tx)
        .await?
        .is_some();
        if found {
            sqlx::query("SELECT pg_notify('tts_cancel', $1)")
                .bind(id.to_string())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(found)
    }

    /// Returns whether a streaming TTS request has been cancelled.
    pub async fn is_tts_request_cancelled(
        &self,
        owner: ResourceOwner,
        id: Uuid,
    ) -> Result<bool, StoreError> {
        let cancelled: Option<bool> = sqlx::query_scalar(
            "SELECT cancelled FROM tts_requests \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3",
        )
        .bind(id)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&self.pool)
        .await?;
        Ok(cancelled.unwrap_or(true))
    }

    /// Creates a speaker identity supplied by the caller.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn create_speaker(
        &self,
        owner: ResourceOwner,
        external_id: &str,
        display_name: Option<&str>,
        candidate_names: &[String],
    ) -> Result<SpeakerId, StoreError> {
        self.create_speaker_for_user(owner, external_id, display_name, candidate_names, None)
            .await
    }

    /// Creates a speaker identity associated with an app-local user reference.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn create_speaker_for_user(
        &self,
        owner: ResourceOwner,
        external_id: &str,
        display_name: Option<&str>,
        candidate_names: &[String],
        user_ref: Option<&str>,
    ) -> Result<SpeakerId, StoreError> {
        let id = SpeakerId::new();
        let mut tx = self.pool.begin().await?;
        create_speaker_with_user_ref_tx(
            &mut tx,
            owner,
            id,
            external_id,
            display_name,
            candidate_names,
            user_ref,
        )
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Returns a speaker by platform identifier.
    pub async fn get_speaker(
        &self,
        owner: ResourceOwner,
        id: SpeakerId,
    ) -> Result<Option<SpeakerRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT id, external_id, display_name, candidate_names FROM speakers \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3",
        )
        .bind(id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(SpeakerRecord {
            id: SpeakerId(row.try_get("id")?),
            external_id: row.try_get("external_id")?,
            display_name: row.try_get("display_name")?,
            candidate_names: row.try_get("candidate_names")?,
        }))
    }

    /// Stores a speaker sample's audio metadata and embedding atomically.
    #[tracing::instrument(level = "debug", skip_all, fields(speaker_id = %speaker_id, embedding_dim = embedding.len()))]
    pub async fn add_speaker_sample(
        &self,
        owner: ResourceOwner,
        speaker_id: SpeakerId,
        audio: &AudioObject,
        embedding: &[f32],
        embedding_model: &str,
    ) -> Result<SpeakerSampleId, StoreError> {
        let embedding = validate_embedding(embedding)?;
        if embedding_model.trim().is_empty() {
            return Err(StoreError::Validation(
                "embedding model identifier must not be empty".into(),
            ));
        }
        let mut tx = self.pool.begin().await?;
        let owns_speaker = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM speakers \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3)",
        )
        .bind(speaker_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_one(&mut *tx)
        .await?;
        if !owns_speaker {
            return Err(StoreError::NotFound("speaker not found".into()));
        }
        sqlx::query(
            "INSERT INTO audio_objects \
             (id, destination, object_key, media_type, size_bytes, tenant_id, app_id, user_ref) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, \
                     (SELECT user_ref FROM speakers WHERE id = $8 AND tenant_id = $6 AND app_id = $7))",
        )
        .bind(audio.id.0)
        .bind(&audio.destination)
        .bind(&audio.object_key)
        .bind(&audio.media_type)
        .bind(audio.size_bytes)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(speaker_id.0)
        .execute(&mut *tx)
        .await?;
        let sample_id = SpeakerSampleId::new();
        sqlx::query(
            "INSERT INTO speaker_samples \
             (id, speaker_id, audio_id, embedding, embedding_model, tenant_id, app_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(sample_id.0)
        .bind(speaker_id.0)
        .bind(audio.id.0)
        .bind(&embedding)
        .bind(embedding_model)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(sample_id)
    }

    /// Lists a speaker's samples and retained audio metadata.
    pub async fn list_speaker_samples(
        &self,
        owner: ResourceOwner,
        speaker_id: SpeakerId,
    ) -> Result<Vec<SpeakerSampleRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT s.id, s.speaker_id, s.embedding, s.embedding_model, a.id AS audio_id, \
                    a.destination, a.object_key, a.media_type, a.size_bytes \
             FROM speaker_samples s JOIN audio_objects a ON a.id = s.audio_id \
             WHERE s.speaker_id = $1 AND s.tenant_id = $2 AND s.app_id = $3 \
             ORDER BY s.created_at",
        )
        .bind(speaker_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                let embedding: Vec<f64> = row.try_get("embedding")?;
                Ok(SpeakerSampleRecord {
                    id: SpeakerSampleId(row.try_get("id")?),
                    speaker_id: SpeakerId(row.try_get("speaker_id")?),
                    audio: AudioObject {
                        id: AudioObjectId(row.try_get("audio_id")?),
                        destination: row.try_get("destination")?,
                        object_key: row.try_get("object_key")?,
                        media_type: row.try_get("media_type")?,
                        size_bytes: row.try_get("size_bytes")?,
                    },
                    embedding: embedding.into_iter().map(|value| value as f32).collect(),
                    embedding_model: row.try_get("embedding_model")?,
                })
            })
            .collect()
    }

    /// Lists stored samples whose embedding model differs from `current_model`.
    #[tracing::instrument(level = "debug", skip_all, fields(current_model))]
    pub async fn list_stale_speaker_samples(
        &self,
        current_model: &str,
    ) -> Result<Vec<StaleSpeakerSample>, StoreError> {
        let rows = sqlx::query(
            "SELECT s.id, s.speaker_id, s.tenant_id, s.app_id, s.embedding_model, \
                    a.id AS audio_id, a.destination, a.object_key, a.media_type, a.size_bytes \
             FROM speaker_samples s JOIN audio_objects a ON a.id = s.audio_id \
             WHERE s.embedding_model <> $1 \
             ORDER BY s.created_at",
        )
        .bind(current_model)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(StaleSpeakerSample {
                    sample_id: SpeakerSampleId(row.try_get("id")?),
                    owner: ResourceOwner {
                        tenant_id: sap_domain::TenantId(row.try_get("tenant_id")?),
                        app_id: sap_domain::AppId(row.try_get("app_id")?),
                    },
                    speaker_id: SpeakerId(row.try_get("speaker_id")?),
                    audio: AudioObject {
                        id: AudioObjectId(row.try_get("audio_id")?),
                        destination: row.try_get("destination")?,
                        object_key: row.try_get("object_key")?,
                        media_type: row.try_get("media_type")?,
                        size_bytes: row.try_get("size_bytes")?,
                    },
                    embedding_model: row.try_get("embedding_model")?,
                })
            })
            .collect()
    }

    /// Replaces a sample embedding and records the model that produced it.
    #[tracing::instrument(level = "debug", skip_all, fields(sample_id = %sample_id, embedding_dim = embedding.len()))]
    pub async fn update_speaker_sample_embedding(
        &self,
        sample_id: SpeakerSampleId,
        embedding: &[f32],
        embedding_model: &str,
    ) -> Result<bool, StoreError> {
        let embedding = validate_embedding(embedding)?;
        if embedding_model.trim().is_empty() {
            return Err(StoreError::Validation(
                "embedding model identifier must not be empty".into(),
            ));
        }
        let result = sqlx::query(
            "UPDATE speaker_samples SET embedding = $1, embedding_model = $2 WHERE id = $3",
        )
        .bind(&embedding)
        .bind(embedding_model)
        .bind(sample_id.0)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Lists every speaker with its sample embeddings from `embedding_model` for matching.
    #[tracing::instrument(level = "debug", skip_all, fields(embedding_model))]
    pub async fn list_speakers_with_embeddings(
        &self,
        owner: ResourceOwner,
        embedding_model: &str,
    ) -> Result<Vec<SpeakerWithEmbeddings>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, external_id, display_name, candidate_names FROM speakers \
             WHERE tenant_id = $1 AND app_id = $2 ORDER BY created_at",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_all(&self.pool)
        .await?;
        let mut output = Vec::with_capacity(rows.len());
        for row in rows {
            let speaker = SpeakerRecord {
                id: SpeakerId(row.try_get("id")?),
                external_id: row.try_get("external_id")?,
                display_name: row.try_get("display_name")?,
                candidate_names: row.try_get("candidate_names")?,
            };
            let embeddings = self
                .list_speaker_samples(owner, speaker.id)
                .await?
                .into_iter()
                .filter(|sample| sample.embedding_model == embedding_model)
                .map(|sample| sample.embedding)
                .collect();
            output.push(SpeakerWithEmbeddings {
                speaker,
                embeddings,
            });
        }
        Ok(output)
    }

    /// Removes one sample and returns the audio object whose bytes should be deleted.
    #[tracing::instrument(level = "debug", skip_all, fields(speaker_id = %speaker_id, sample_id = %sample_id))]
    pub async fn delete_speaker_sample(
        &self,
        owner: ResourceOwner,
        speaker_id: SpeakerId,
        sample_id: SpeakerSampleId,
    ) -> Result<Option<AudioObject>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let audio_id: Option<Uuid> = sqlx::query_scalar(
            "DELETE FROM speaker_samples \
             WHERE id = $1 AND speaker_id = $2 AND tenant_id = $3 AND app_id = $4 \
             RETURNING audio_id",
        )
        .bind(sample_id.0)
        .bind(speaker_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(audio_id) = audio_id else {
            tx.commit().await?;
            return Ok(None);
        };
        let row = sqlx::query(
            "DELETE FROM audio_objects \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3 \
             RETURNING id, destination, object_key, media_type, size_bytes",
        )
        .bind(audio_id)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_one(&mut *tx)
        .await?;
        let audio = AudioObject {
            id: AudioObjectId(row.try_get("id")?),
            destination: row.try_get("destination")?,
            object_key: row.try_get("object_key")?,
            media_type: row.try_get("media_type")?,
            size_bytes: row.try_get("size_bytes")?,
        };
        tx.commit().await?;
        Ok(Some(audio))
    }

    /// Deletes a speaker and returns the audio objects whose bytes should be deleted.
    #[tracing::instrument(level = "debug", skip_all, fields(speaker_id = %speaker_id))]
    pub async fn delete_speaker(
        &self,
        owner: ResourceOwner,
        speaker_id: SpeakerId,
    ) -> Result<Vec<AudioObject>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let rows = sqlx::query(
            "SELECT a.id, a.destination, a.object_key, a.media_type, a.size_bytes \
             FROM speaker_samples s JOIN audio_objects a ON a.id = s.audio_id \
             WHERE s.speaker_id = $1 AND s.tenant_id = $2 AND s.app_id = $3 \
             FOR UPDATE OF a",
        )
        .bind(speaker_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_all(&mut *tx)
        .await?;
        let objects: Vec<AudioObject> = rows
            .into_iter()
            .map(|row| {
                Ok(AudioObject {
                    id: AudioObjectId(row.try_get("id")?),
                    destination: row.try_get("destination")?,
                    object_key: row.try_get("object_key")?,
                    media_type: row.try_get("media_type")?,
                    size_bytes: row.try_get("size_bytes")?,
                })
            })
            .collect::<Result<_, StoreError>>()?;
        sqlx::query("DELETE FROM speakers WHERE id = $1 AND tenant_id = $2 AND app_id = $3")
            .bind(speaker_id.0)
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .execute(&mut *tx)
            .await?;
        for object in &objects {
            sqlx::query(
                "DELETE FROM audio_objects \
                 WHERE id = $1 AND tenant_id = $2 AND app_id = $3",
            )
            .bind(object.id.0)
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(objects)
    }
}

async fn session_job_ids(
    tx: &mut Transaction<'_, Postgres>,
    session_id: SessionId,
) -> Result<Vec<Uuid>, StoreError> {
    let job_ids = sqlx::query_scalar::<_, Uuid>(
        "SELECT job_id FROM session_jobs WHERE session_id = $1 \
         ORDER BY stream_id, channel_index",
    )
    .bind(session_id.0)
    .fetch_all(&mut **tx)
    .await?;
    Ok(job_ids)
}

async fn session_chunks_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    session_id: SessionId,
) -> Result<Vec<SessionChunk>, StoreError> {
    let rows = sqlx::query(
        "SELECT stream_id, channel_index, sequence_index, object_key, size_bytes, checksum_sha256 \
         FROM session_chunks WHERE session_id = $1 \
           AND tenant_id = $2 AND app_id = $3 \
         ORDER BY stream_id, channel_index, sequence_index",
    )
    .bind(session_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(SessionChunk {
                stream_id: u16::try_from(row.try_get::<i32, _>("stream_id")?)
                    .map_err(|_| StoreError::InvalidData("invalid stream id".into()))?,
                channel_index: u16::try_from(row.try_get::<i32, _>("channel_index")?)
                    .map_err(|_| StoreError::InvalidData("invalid channel".into()))?,
                sequence_index: u64::try_from(row.try_get::<i64, _>("sequence_index")?)
                    .map_err(|_| StoreError::InvalidData("invalid sequence".into()))?,
                object_key: row.try_get("object_key")?,
                size_bytes: row.try_get("size_bytes")?,
                checksum_sha256: row.try_get("checksum_sha256")?,
            })
        })
        .collect()
}

async fn session_combos_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    session_id: SessionId,
) -> Result<Vec<(i32, i32)>, StoreError> {
    let rows = sqlx::query(
        "SELECT DISTINCT stream_id, channel_index FROM session_chunks \
         WHERE session_id = $1 AND tenant_id = $2 AND app_id = $3 \
         ORDER BY stream_id, channel_index",
    )
    .bind(session_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|row| Ok((row.try_get("stream_id")?, row.try_get("channel_index")?)))
        .collect()
}

async fn close_session_input(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    session_id: SessionId,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE sessions SET status = 'closed', closed_at = now() \
         WHERE id = $1 AND tenant_id = $2 AND app_id = $3",
    )
    .bind(session_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .execute(&mut **tx)
    .await?;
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
    sqlx::query(
        "DELETE FROM live_tickets \
         WHERE (resource_kind = 'recording' AND resource_id IN ( \
                    SELECT id FROM recordings \
                    WHERE session_id = $1 AND tenant_id = $2 AND app_id = $3)) \
            OR (resource_kind = 'conversation' AND resource_id IN ( \
                    SELECT id FROM conversations \
                    WHERE session_id = $1 AND tenant_id = $2 AND app_id = $3))",
    )
    .bind(session_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "DELETE FROM recording_reconnect_tokens \
         WHERE session_id = $1 AND tenant_id = $2 AND app_id = $3",
    )
    .bind(session_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn enqueue_session_assembly(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    session_id: SessionId,
    user_ref: Option<&str>,
    quota_reservation: Option<Uuid>,
    policy: &Value,
    combos: &[(i32, i32)],
) -> Result<Vec<JobId>, StoreError> {
    if combos.is_empty() {
        return Ok(Vec::new());
    }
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
    validate_queue(&queue)?;
    let priority = policy
        .get("priority")
        .and_then(Value::as_i64)
        .map_or(default_priority, |value| {
            i16::try_from(value).unwrap_or(0).clamp(0, 2)
        });
    let mut job_ids = Vec::with_capacity(combos.len());
    for &(stream_id, channel_index) in combos {
        let job_id = JobId::new();
        let trace_parent = sap_telemetry::current_traceparent();
        sqlx::query(
            "INSERT INTO jobs \
             (id, session_id, policy, status, queue, priority, tenant_id, app_id, \
              user_ref, quota_reservation_id, trace_parent) \
             VALUES ($1, $2, $3, 'queued', $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(job_id.0)
        .bind(session_id.0)
        .bind(policy)
        .bind(&queue)
        .bind(priority)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .bind(quota_reservation)
        .bind(trace_parent.as_deref())
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "INSERT INTO work_items \
             (id, job_id, kind, input, status, max_attempts, queue, priority, tenant_id, app_id) \
             VALUES ($1, $2, 'assemble_session', $3, 'pending', 3, $4, $5, $6, $7)",
        )
        .bind(WorkId::new().0)
        .bind(job_id.0)
        .bind(serde_json::json!({
            "session_id": session_id,
            "stream_id": stream_id,
            "channel_index": channel_index,
        }))
        .bind(&queue)
        .bind(priority)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "INSERT INTO session_jobs \
             (session_id, stream_id, channel_index, job_id, tenant_id, app_id) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(session_id.0)
        .bind(stream_id)
        .bind(channel_index)
        .bind(job_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(&mut **tx)
        .await?;
        webhooks::emit_webhook_event_tx(
            tx,
            owner,
            "job.created",
            serde_json::json!({"job_id": job_id, "audio_id": null}),
        )
        .await?;
        job_ids.push(job_id);
    }
    sqlx::query(
        "UPDATE sessions SET final_job_id = $1 \
         WHERE id = $2 AND tenant_id = $3 AND app_id = $4",
    )
    .bind(job_ids[0].0)
    .bind(session_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .execute(&mut **tx)
    .await?;
    Ok(job_ids)
}

async fn fail_job_if_inactive(
    tx: &mut Transaction<'_, Postgres>,
    job_id: Uuid,
) -> Result<bool, StoreError> {
    let changed = sqlx::query(
        "UPDATE jobs SET status = 'failed', updated_at = now() \
         WHERE id = $1 AND status <> 'failed' AND NOT EXISTS ( \
             SELECT 1 FROM work_items WHERE job_id = $1 \
             AND status IN ('pending', 'leased') \
         ) RETURNING 1",
    )
    .bind(job_id)
    .fetch_optional(&mut **tx)
    .await?
    .is_some();
    if changed {
        recordings::flush_deferred_for_failed_job_tx(tx, job_id).await?;
        emit_recording_status_event(tx, job_id).await?;
    }
    Ok(changed)
}

/// Creates an active conversation for an owned session inside an existing transaction.
pub async fn create_conversation_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    id: ConversationId,
    session_id: SessionId,
    config: Value,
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
        "INSERT INTO conversations \
         (id, session_id, state, config, tenant_id, app_id) \
         VALUES ($1, $2, 'active', $3, $4, $5)",
    )
    .bind(id.0)
    .bind(session_id.0)
    .bind(config)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn emit_recording_status_event(
    tx: &mut Transaction<'_, Postgres>,
    job_id: Uuid,
) -> Result<(), StoreError> {
    let row = sqlx::query(
        "SELECT j.session_id, s.status AS session_status, r.id AS recording_id, \
                r.source AS recording_source, r.tenant_id, r.app_id \
         FROM jobs j \
         JOIN sessions s ON s.id = j.session_id \
         JOIN recordings r ON r.session_id = s.id \
         WHERE j.id = $1",
    )
    .bind(job_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(());
    };
    let session_id: Uuid = row.try_get("session_id")?;
    let session_status: String = row.try_get("session_status")?;
    let recording_id: Uuid = row.try_get("recording_id")?;
    let tenant_id: Uuid = row.try_get("tenant_id")?;
    let app_id: Uuid = row.try_get("app_id")?;
    let source_text: String = row.try_get("recording_source")?;
    let source = match source_text.as_str() {
        "live" => RecordingSource::Live,
        "upload" => RecordingSource::Upload,
        _ => return Ok(()),
    };
    let part_rows = sqlx::query(
        "SELECT part.stream_id, part.channel_index, \
            EXISTS ( \
                SELECT 1 FROM transcripts t JOIN jobs tj ON tj.id = t.job_id \
                WHERE tj.session_id = $1 AND t.status = 'final' \
                  AND COALESCE(t.stream_id, 0) = part.stream_id \
                  AND COALESCE(t.channel_index, 0) = part.channel_index \
            ) AS has_final, \
            EXISTS ( \
                SELECT 1 FROM session_jobs sj JOIN jobs pj ON pj.id = sj.job_id \
                WHERE sj.session_id = $1 AND sj.stream_id = part.stream_id \
                  AND sj.channel_index = part.channel_index AND pj.status = 'failed' \
            ) AS has_failed, \
            EXISTS ( \
                SELECT 1 FROM session_jobs sj JOIN jobs pj ON pj.id = sj.job_id \
                WHERE sj.session_id = $1 AND sj.stream_id = part.stream_id \
                  AND sj.channel_index = part.channel_index \
                  AND pj.status IN ('queued', 'running') \
            ) AS has_active \
         FROM ( \
            SELECT DISTINCT stream_id, channel_index FROM session_chunks \
            WHERE session_id = $1 \
            UNION \
            SELECT stream_id, channel_index FROM session_jobs \
            WHERE session_id = $1 \
         ) part",
    )
    .bind(session_id)
    .fetch_all(&mut **tx)
    .await?;
    let echo_active: bool = sqlx::query_scalar(
        "SELECT EXISTS ( \
            SELECT 1 FROM jobs j JOIN work_items w ON w.job_id = j.id \
            WHERE j.session_id = $1 AND j.tenant_id = $2 AND j.app_id = $3 \
              AND w.kind = 'track_echo' AND w.status IN ('pending', 'leased') \
        )",
    )
    .bind(session_id)
    .bind(tenant_id)
    .bind(app_id)
    .fetch_one(&mut **tx)
    .await?;
    let mut processing = echo_active;
    let mut part_statuses = Vec::with_capacity(part_rows.len());
    for part in part_rows {
        let has_final: bool = part.try_get("has_final")?;
        let has_failed: bool = part.try_get("has_failed")?;
        let has_active: bool = part.try_get("has_active")?;
        if has_active {
            processing = true;
        }
        let status = if has_final {
            sap_domain::RecordingPartStatus::Ready
        } else if has_failed {
            sap_domain::RecordingPartStatus::Failed
        } else {
            sap_domain::RecordingPartStatus::Processing
        };
        part_statuses.push(status);
    }
    let status =
        derive_recording_status(session_status == "open", source, &part_statuses, processing);
    let latest_status: Option<String> = sqlx::query_scalar(
        "SELECT payload->>'status' FROM recording_events \
         WHERE recording_id = $1 AND tenant_id = $2 AND app_id = $3 \
           AND event_type = 'status' \
         ORDER BY id DESC LIMIT 1",
    )
    .bind(recording_id)
    .bind(tenant_id)
    .bind(app_id)
    .fetch_optional(&mut **tx)
    .await?;
    if latest_status.as_deref() == Some(status.as_str()) {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO recording_events \
         (recording_id, event_type, payload, tenant_id, app_id) \
         VALUES ($1, 'status', jsonb_build_object('status', $2::text), $3, $4)",
    )
    .bind(recording_id)
    .bind(status.as_str())
    .bind(tenant_id)
    .bind(app_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Stops an active conversation inside an existing transaction.
///
/// Returns `None` when the conversation does not exist, otherwise whether it changed.
pub async fn stop_conversation_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    id: ConversationId,
) -> Result<Option<bool>, StoreError> {
    let row = sqlx::query(
        "SELECT session_id, state FROM conversations \
         WHERE id = $1 AND tenant_id = $2 AND app_id = $3 FOR UPDATE",
    )
    .bind(id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let state: String = row.try_get("state")?;
    if state != "active" {
        return Ok(Some(false));
    }
    let session_id: Uuid = row.try_get("session_id")?;
    sqlx::query(
        "UPDATE conversations SET state = 'stopped', stopped_at = now() \
         WHERE id = $1 AND tenant_id = $2 AND app_id = $3",
    )
    .bind(id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .execute(&mut **tx)
    .await?;
    let status: Option<String> = sqlx::query_scalar(
        "SELECT status FROM sessions \
         WHERE id = $1 AND tenant_id = $2 AND app_id = $3 FOR UPDATE",
    )
    .bind(session_id)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_optional(&mut **tx)
    .await?;
    if status.as_deref() == Some("open") {
        close_session_input(tx, owner, SessionId(session_id)).await?;
    }
    Ok(Some(true))
}

/// Creates a speaker inside an existing transaction.
pub async fn create_speaker_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    id: SpeakerId,
    external_id: &str,
    display_name: Option<&str>,
    candidate_names: &[String],
) -> Result<(), StoreError> {
    create_speaker_with_user_ref_tx(
        tx,
        owner,
        id,
        external_id,
        display_name,
        candidate_names,
        None,
    )
    .await
}

/// Creates a speaker inside an existing transaction with an optional app user attribution.
#[allow(clippy::too_many_arguments)]
pub async fn create_speaker_with_user_ref_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    id: SpeakerId,
    external_id: &str,
    display_name: Option<&str>,
    candidate_names: &[String],
    user_ref: Option<&str>,
) -> Result<(), StoreError> {
    if external_id.trim().is_empty() {
        return Err(StoreError::Validation(
            "external_id must not be empty".into(),
        ));
    }
    sap_domain::validate_candidate_names(candidate_names).map_err(StoreError::Validation)?;
    sqlx::query(
        "INSERT INTO speakers \
         (id, external_id, display_name, candidate_names, tenant_id, app_id, user_ref) \
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(id.0)
    .bind(external_id)
    .bind(display_name)
    .bind(candidate_names.to_vec())
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .bind(user_ref)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Stores a completed conversation turn inside an existing transaction.
pub async fn add_turn_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    conversation_id: ConversationId,
    user_text: &str,
    assistant_text: &str,
) -> Result<TurnId, StoreError> {
    add_turn_with_usage_tx(tx, owner, conversation_id, user_text, assistant_text, None).await
}

/// Stores a completed conversation turn and optional usage inside a transaction.
pub async fn add_turn_with_usage_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    conversation_id: ConversationId,
    user_text: &str,
    assistant_text: &str,
    usage: Option<NewUsageRecord>,
) -> Result<TurnId, StoreError> {
    let row = sqlx::query(
        "SELECT state, session_id FROM conversations \
         WHERE id = $1 AND tenant_id = $2 AND app_id = $3 FOR SHARE",
    )
    .bind(conversation_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(|| StoreError::NotFound("conversation not found".into()))?;
    let state: String = row.try_get("state")?;
    if state != "active" {
        return Err(StoreError::Validation("conversation is stopped".into()));
    }
    let session_id: Uuid = row.try_get("session_id")?;
    let id = TurnId::new();
    sqlx::query(
        "INSERT INTO conversation_turns \
         (id, conversation_id, user_text, assistant_text, tenant_id, app_id) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id.0)
    .bind(conversation_id.0)
    .bind(user_text)
    .bind(assistant_text)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .execute(&mut **tx)
    .await?;
    if let Some(mut usage) = usage {
        if usage.idempotency_key.is_empty() {
            usage.idempotency_key = format!("{}:{}:{}", usage.operation, id.0, usage.dimension);
        }
        if usage.conversation_id.is_none() {
            usage.conversation_id = Some(conversation_id.0);
        }
        if usage.session_id.is_none() {
            usage.session_id = Some(session_id);
        }
        ledger::append_usage_tx(tx, &usage).await?;
    }
    Ok(id)
}

/// Associates a job with its active concurrency reservation inside a transaction.
pub async fn set_job_quota_reservation_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    job_id: JobId,
    reservation_id: Uuid,
) -> Result<(), StoreError> {
    let result = sqlx::query(
        "UPDATE jobs SET quota_reservation_id = $3 \
         WHERE id = $1 AND tenant_id = $2 AND app_id = $4",
    )
    .bind(job_id.0)
    .bind(owner.tenant_id.0)
    .bind(reservation_id)
    .bind(owner.app_id.0)
    .execute(&mut **tx)
    .await?;
    if result.rows_affected() != 1 {
        return Err(StoreError::NotFound("job not found".into()));
    }
    Ok(())
}

/// Associates a live session with its active concurrency reservation inside a transaction.
pub async fn set_session_quota_reservation_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    session_id: SessionId,
    reservation_id: Uuid,
) -> Result<(), StoreError> {
    let result = sqlx::query(
        "UPDATE sessions SET quota_reservation_id = $3 \
         WHERE id = $1 AND tenant_id = $2 AND app_id = $4",
    )
    .bind(session_id.0)
    .bind(owner.tenant_id.0)
    .bind(reservation_id)
    .bind(owner.app_id.0)
    .execute(&mut **tx)
    .await?;
    if result.rows_affected() != 1 {
        return Err(StoreError::NotFound("session not found".into()));
    }
    Ok(())
}

/// Sets the first billing user reference on a session inside a transaction.
pub async fn set_session_user_ref_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    session_id: SessionId,
    user_ref: &str,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE sessions SET user_ref = $3 \
         WHERE id = $1 AND tenant_id = $2 AND app_id = $4 AND user_ref IS NULL",
    )
    .bind(session_id.0)
    .bind(owner.tenant_id.0)
    .bind(user_ref)
    .bind(owner.app_id.0)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Creates an open session inside an existing transaction.
#[allow(clippy::too_many_arguments)]
pub async fn create_session_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    id: SessionId,
    destination: &str,
    draft_mode: DraftMode,
    media_type: &str,
    policy: Value,
    track_relationships: &[TrackRelationship],
) -> Result<(), StoreError> {
    validate_track_relationships(track_relationships).map_err(StoreError::Validation)?;
    let track_relationships = serde_json::to_value(track_relationships)
        .map_err(|error| StoreError::InvalidData(error.to_string()))?;
    sqlx::query(
        "INSERT INTO sessions \
         (id, destination, draft_mode, media_type, policy, status, tenant_id, app_id, \
          track_relationships) \
         VALUES ($1, $2, $3, $4, $5, 'open', $6, $7, $8)",
    )
    .bind(id.0)
    .bind(destination)
    .bind(draft_mode.as_str())
    .bind(media_type)
    .bind(policy)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .bind(track_relationships)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Creates a job and its first work item inside an existing transaction.
pub async fn create_job_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    audio_id: AudioObjectId,
    policy: Value,
    queue: &str,
    priority: i16,
) -> Result<JobId, StoreError> {
    create_job_in_tx_with_user_ref(tx, owner, audio_id, policy, queue, priority, None).await
}

/// Creates a job and its first work item, attributing it to an explicit user reference.
#[allow(clippy::too_many_arguments)]
pub async fn create_job_in_tx_with_user_ref(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    audio_id: AudioObjectId,
    policy: Value,
    queue: &str,
    priority: i16,
    user_ref: Option<&str>,
) -> Result<JobId, StoreError> {
    validate_queue(queue)?;
    validate_priority(priority)?;
    let exists = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM audio_objects \
         WHERE id = $1 AND tenant_id = $2 AND app_id = $3)",
    )
    .bind(audio_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_one(&mut **tx)
    .await?;
    if !exists {
        return Err(StoreError::NotFound("audio object not found".into()));
    }
    let linked_session: Option<Uuid> = sqlx::query_scalar(
        "SELECT session_id FROM audio_objects \
         WHERE id = $1 AND tenant_id = $2 AND app_id = $3",
    )
    .bind(audio_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_one(&mut **tx)
    .await?;
    let job_id = JobId::new();
    let trace_parent = sap_telemetry::current_traceparent();
    if let Some(session_id) = linked_session {
        let session_row = sqlx::query(
            "SELECT status, user_ref FROM sessions \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3 FOR UPDATE",
        )
        .bind(session_id)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_optional(&mut **tx)
        .await?;
        let Some(session_row) = session_row else {
            return Err(StoreError::InvalidData("linked session not found".into()));
        };
        let session_status: String = session_row.try_get("status")?;
        let session_user_ref: Option<String> = session_row.try_get("user_ref")?;
        let job_user_ref = user_ref.map(str::to_owned).or(session_user_ref);
        if session_status == "open" {
            close_session_input(tx, owner, SessionId(session_id)).await?;
        }
        sqlx::query(
            "INSERT INTO jobs \
             (id, session_id, audio_id, policy, status, queue, priority, tenant_id, app_id, \
              user_ref, trace_parent) \
             VALUES ($1, $2, $3, $4, 'queued', $5, $6, $7, $8, $9, $10)",
        )
        .bind(job_id.0)
        .bind(session_id)
        .bind(audio_id.0)
        .bind(&policy)
        .bind(queue)
        .bind(priority)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(&job_user_ref)
        .bind(trace_parent.as_deref())
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "INSERT INTO session_jobs \
             (session_id, stream_id, channel_index, job_id, tenant_id, app_id) \
             VALUES ($1, 0, 0, $2, $3, $4) \
             ON CONFLICT (session_id, stream_id, channel_index) \
             DO UPDATE SET job_id = EXCLUDED.job_id",
        )
        .bind(session_id)
        .bind(job_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "UPDATE sessions SET final_job_id = $1 \
             WHERE id = $2 AND tenant_id = $3 AND app_id = $4",
        )
        .bind(job_id.0)
        .bind(session_id)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "INSERT INTO work_items \
             (id, job_id, kind, input, status, max_attempts, queue, priority, tenant_id, app_id) \
             VALUES ($1, $2, $3, $4::jsonb || \
                jsonb_build_object('stream_id', 0, 'channel_index', 0), \
                'pending', 3, $5, $6, $7, $8)",
        )
        .bind(WorkId::new().0)
        .bind(job_id.0)
        .bind(WorkKind::Transcribe.as_str())
        .bind(&policy)
        .bind(queue)
        .bind(priority)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(&mut **tx)
        .await?;
    } else {
        sqlx::query(
            "INSERT INTO jobs \
             (id, audio_id, policy, status, queue, priority, tenant_id, app_id, user_ref, \
              trace_parent) \
             VALUES ($1, $2, $3, 'queued', $4, $5, $6, $7, $8, $9)",
        )
        .bind(job_id.0)
        .bind(audio_id.0)
        .bind(&policy)
        .bind(queue)
        .bind(priority)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .bind(trace_parent.as_deref())
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "INSERT INTO work_items \
             (id, job_id, kind, input, status, max_attempts, queue, priority, tenant_id, app_id) \
             VALUES ($1, $2, $3, $4, 'pending', 3, $5, $6, $7, $8)",
        )
        .bind(WorkId::new().0)
        .bind(job_id.0)
        .bind(WorkKind::Transcribe.as_str())
        .bind(&policy)
        .bind(queue)
        .bind(priority)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(&mut **tx)
        .await?;
    }
    webhooks::emit_webhook_event_tx(
        tx,
        owner,
        "job.created",
        serde_json::json!({"job_id": job_id, "audio_id": audio_id}),
    )
    .await?;
    Ok(job_id)
}

/// Records a pre-created TTS request inside an existing transaction.
pub async fn create_tts_request_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    id: Uuid,
) -> Result<(), StoreError> {
    create_tts_request_with_user_ref_tx(tx, owner, id, None).await
}

/// Records a pre-created TTS request with an optional app user attribution.
pub async fn create_tts_request_with_user_ref_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    id: Uuid,
    user_ref: Option<&str>,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO tts_requests (id, tenant_id, app_id, user_ref) VALUES ($1, $2, $3, $4)",
    )
    .bind(id)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .bind(user_ref)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn validate_queue(queue: &str) -> Result<(), StoreError> {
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
    Ok(())
}

fn validate_priority(priority: i16) -> Result<(), StoreError> {
    if !(0..=2).contains(&priority) {
        return Err(StoreError::Validation(
            "priority must be 0 (normal), 1 (high), or 2 (urgent)".into(),
        ));
    }
    Ok(())
}

fn parse_kind(value: &str) -> Result<WorkKind, StoreError> {
    match value {
        "transcribe" => Ok(WorkKind::Transcribe),
        "assemble_session" => Ok(WorkKind::AssembleSession),
        "track_echo" => Ok(WorkKind::TrackEcho),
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

    async fn store() -> (
        tokio::sync::MutexGuard<'static, ()>,
        Store,
        sqlx::pool::PoolConnection<Postgres>,
    ) {
        let guard = TEST_LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;
        let url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
        let store = Store::connect(&url)
            .await
            .expect("connect to test database");
        let mut db_lock = store.pool().acquire().await.unwrap();
        sqlx::query("SELECT pg_advisory_lock(424242)")
            .execute(&mut *db_lock)
            .await
            .unwrap();
        sqlx::query("TRUNCATE audio_objects, jobs, work_items, sessions CASCADE")
            .execute(store.pool())
            .await
            .expect("clear test tables");
        store
            .ensure_local_owner(
                sap_domain::TenantId(Uuid::from_u128(1)),
                sap_domain::AppId(Uuid::from_u128(2)),
                sap_domain::PrincipalId(Uuid::from_u128(3)),
            )
            .await
            .unwrap();
        (guard, store, db_lock)
    }

    fn owner() -> ResourceOwner {
        ResourceOwner {
            tenant_id: sap_domain::TenantId(Uuid::from_u128(1)),
            app_id: sap_domain::AppId(Uuid::from_u128(2)),
        }
    }

    #[tokio::test]
    async fn speaker_samples_track_model_and_list_stale_embeddings() {
        let (_guard, store, _lock) = store().await;
        let owner = owner();
        let speaker = store
            .create_speaker(owner, &format!("s-{}", Uuid::new_v4()), None, &[])
            .await
            .unwrap();
        let audio = AudioObject {
            id: AudioObjectId::new(),
            destination: "local".into(),
            object_key: format!("{}.wav", Uuid::new_v4()),
            media_type: "audio/wav".into(),
            size_bytes: 4,
        };
        let sample = store
            .add_speaker_sample(owner, speaker, &audio, &[0.5, 0.25], "legacy-model")
            .await
            .unwrap();
        let stored = store.list_speaker_samples(owner, speaker).await.unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].embedding_model, "legacy-model");
        let stale = store.list_stale_speaker_samples("new-model").await.unwrap();
        let entry = stale
            .iter()
            .find(|entry| entry.sample_id == sample)
            .expect("stale sample is listed");
        assert_eq!(entry.embedding_model, "legacy-model");
        assert_eq!(entry.audio.id, audio.id);
        assert!(
            store
                .update_speaker_sample_embedding(sample, &[1.0, 0.0], "new-model")
                .await
                .unwrap()
        );
        let updated = store.list_speaker_samples(owner, speaker).await.unwrap();
        assert_eq!(updated[0].embedding_model, "new-model");
        assert_eq!(updated[0].embedding, vec![1.0, 0.0]);
        assert!(
            store
                .list_stale_speaker_samples("new-model")
                .await
                .unwrap()
                .iter()
                .all(|entry| entry.sample_id != sample)
        );
        let second_audio = AudioObject {
            id: AudioObjectId::new(),
            destination: "local".into(),
            object_key: format!("{}.wav", Uuid::new_v4()),
            media_type: "audio/wav".into(),
            size_bytes: 4,
        };
        store
            .add_speaker_sample(owner, speaker, &second_audio, &[0.0, 1.0], "new-model")
            .await
            .unwrap();
        let matching = store
            .list_speakers_with_embeddings(owner, "new-model")
            .await
            .unwrap();
        let entry = matching
            .iter()
            .find(|entry| entry.speaker.id == speaker)
            .expect("speaker is listed");
        assert_eq!(entry.embeddings, vec![vec![1.0, 0.0], vec![0.0, 1.0]]);
        let missing = store
            .list_speakers_with_embeddings(owner, "old-model-2")
            .await
            .unwrap();
        let entry = missing
            .iter()
            .find(|entry| entry.speaker.id == speaker)
            .expect("speaker is listed");
        assert!(entry.embeddings.is_empty());
    }

    async fn queued_job(store: &Store) -> JobId {
        let audio = AudioObject {
            id: AudioObjectId::new(),
            destination: "local".into(),
            object_key: format!("{}.wav", Uuid::new_v4()),
            media_type: "audio/wav".into(),
            size_bytes: 4,
        };
        store.create_audio(owner(), &audio).await.unwrap();
        store
            .create_job(owner(), audio.id, serde_json::json!({"language": "en"}))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn claim_is_exclusive_and_expired_leases_are_fenced() {
        let (_guard, store, _db_lock) = store().await;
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
        let snapshot = store.get_job(owner(), job_id).await.unwrap().unwrap();
        assert_eq!(snapshot.job.status, JobStatus::Succeeded);
        assert_eq!(snapshot.result, Some(serde_json::json!({"text": "ok"})));
    }

    #[tokio::test]
    async fn failed_attempts_retry_then_fail_the_job() {
        let (_guard, store, _db_lock) = store().await;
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

    #[tokio::test]
    async fn client_drafts_require_opt_in_and_closed_sessions_reject_input() {
        let (_guard, store, _db_lock) = store().await;
        let server_session = store
            .create_session(
                owner(),
                "local",
                DraftMode::Server,
                "audio/wav",
                serde_json::json!({}),
            )
            .await
            .unwrap();
        let draft = DraftAnnotation {
            draft_id: None,
            revision: None,
            stream_id: 0,
            channel_index: 0,
            start_ms: 0,
            end_ms: 1000,
            text: "untrusted".into(),
        };
        assert!(matches!(
            store.add_draft(owner(), server_session, &draft).await,
            Err(StoreError::Validation(_))
        ));

        let session = store
            .create_session(
                owner(),
                "local",
                DraftMode::Client,
                "audio/wav",
                serde_json::json!({}),
            )
            .await
            .unwrap();
        store.add_draft(owner(), session, &draft).await.unwrap();
        let mut invalid = draft.clone();
        invalid.start_ms = 2000;
        invalid.end_ms = 10;
        assert!(matches!(
            store.add_draft(owner(), session, &invalid).await,
            Err(StoreError::Validation(_))
        ));
        store
            .add_session_chunk(owner(), session, 0, 0, 0, "chunk-0", 10)
            .await
            .unwrap();
        assert!(
            !store
                .add_session_chunk(owner(), session, 0, 0, 0, "chunk-0", 10)
                .await
                .unwrap()
        );
        assert!(
            !store
                .close_session(owner(), session)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            store
                .add_session_chunk(owner(), session, 0, 0, 1, "chunk-1", 10)
                .await,
            Err(StoreError::Validation(_))
        ));
    }

    #[tokio::test]
    async fn retention_prunes_only_finished_old_jobs() {
        let (_guard, store, _db_lock) = store().await;
        let job = queued_job(&store).await;
        let claim = store
            .claim("worker", &[WorkKind::Transcribe], Duration::from_secs(30))
            .await
            .unwrap()
            .unwrap();
        store.complete(&claim, serde_json::json!({})).await.unwrap();
        let pending_job = queued_job(&store).await;
        sqlx::query("UPDATE jobs SET updated_at = now() - interval '1 day' WHERE id = $1")
            .bind(job.0)
            .execute(store.pool())
            .await
            .unwrap();
        let objects = store
            .prune_finished_jobs(Duration::from_secs(3600))
            .await
            .unwrap();
        assert_eq!(objects.audio.len(), 1);
        assert!(store.get_job(owner(), job).await.unwrap().is_none());
        assert!(store.get_job(owner(), pending_job).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn stage_results_match_identity_and_reject_stale_writers() {
        let (_guard, store, _db_lock) = store().await;
        let job = queued_job(&store).await;
        let audio_id = store
            .get_job(owner(), job)
            .await
            .unwrap()
            .unwrap()
            .job
            .audio_id;
        let first = store
            .claim("worker-a", &[WorkKind::Transcribe], Duration::from_secs(30))
            .await
            .unwrap()
            .unwrap();
        let audio = serde_json::json!({"id": audio_id.0, "media_type": "audio/wav"});
        let policy = serde_json::json!({"language": "en"});
        let models = serde_json::json!({"asr": {"base_url": "model-a"}});
        store
            .save_stage_result(
                &first,
                "asr_window",
                0,
                audio_id,
                &audio,
                &policy,
                &models,
                &serde_json::json!({"text": "first"}),
            )
            .await
            .unwrap();
        assert_eq!(
            store
                .load_stage_result(&first, "asr_window", 0, audio_id, &audio, &policy, &models)
                .await
                .unwrap(),
            Some(serde_json::json!({"text": "first"}))
        );
        assert!(
            store
                .load_stage_result(
                    &first,
                    "asr_window",
                    0,
                    audio_id,
                    &serde_json::json!({"id": audio_id.0, "media_type": "audio/ogg"}),
                    &policy,
                    &models,
                )
                .await
                .unwrap()
                .is_none(),
            "changed audio identity must not reuse a saved result"
        );
        assert!(
            store
                .load_stage_result(
                    &first,
                    "asr_window",
                    0,
                    audio_id,
                    &audio,
                    &serde_json::json!({"language": "fr"}),
                    &models,
                )
                .await
                .unwrap()
                .is_none(),
            "changed policy must not reuse a saved result"
        );
        let other_models = serde_json::json!({"asr": {"base_url": "model-b"}});
        assert!(
            store
                .load_stage_result(
                    &first,
                    "asr_window",
                    0,
                    audio_id,
                    &audio,
                    &policy,
                    &other_models,
                )
                .await
                .unwrap()
                .is_none(),
            "changed model identity must not reuse a saved result"
        );

        sqlx::query("UPDATE work_items SET lease_expires_at = now() - interval '1 second'")
            .execute(store.pool())
            .await
            .unwrap();
        let second = store
            .claim("worker-b", &[WorkKind::Transcribe], Duration::from_secs(30))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.fencing_token, first.fencing_token + 1);
        assert!(matches!(
            store
                .save_stage_result(
                    &first,
                    "asr_window",
                    0,
                    audio_id,
                    &audio,
                    &policy,
                    &models,
                    &serde_json::json!({"text": "stale"}),
                )
                .await,
            Err(StoreError::LeaseLost)
        ));
        assert_eq!(
            store
                .load_stage_result(&second, "asr_window", 0, audio_id, &audio, &policy, &models)
                .await
                .unwrap(),
            Some(serde_json::json!({"text": "first"}))
        );

        store
            .save_stage_result(
                &second,
                "asr_window",
                0,
                audio_id,
                &audio,
                &policy,
                &other_models,
                &serde_json::json!({"text": "second"}),
            )
            .await
            .unwrap();
        assert!(
            store
                .load_stage_result(&second, "asr_window", 0, audio_id, &audio, &policy, &models)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            store
                .load_stage_result(
                    &second,
                    "asr_window",
                    0,
                    audio_id,
                    &audio,
                    &policy,
                    &other_models,
                )
                .await
                .unwrap(),
            Some(serde_json::json!({"text": "second"}))
        );
    }

    #[tokio::test]
    async fn retention_deletes_intermediate_stage_results() {
        let (_guard, store, _db_lock) = store().await;
        let job = queued_job(&store).await;
        let audio_id = store
            .get_job(owner(), job)
            .await
            .unwrap()
            .unwrap()
            .job
            .audio_id;
        let claim = store
            .claim("worker", &[WorkKind::Transcribe], Duration::from_secs(30))
            .await
            .unwrap()
            .unwrap();
        store
            .save_stage_result(
                &claim,
                "asr_window",
                0,
                audio_id,
                &serde_json::json!({"id": audio_id.0}),
                &serde_json::json!({"language": "en"}),
                &serde_json::json!({"asr": "model-a"}),
                &serde_json::json!({"text": "cached"}),
            )
            .await
            .unwrap();
        store.complete(&claim, serde_json::json!({})).await.unwrap();
        sqlx::query("UPDATE jobs SET updated_at = now() - interval '1 day' WHERE id = $1")
            .bind(job.0)
            .execute(store.pool())
            .await
            .unwrap();
        store
            .prune_finished_jobs(Duration::from_secs(3600))
            .await
            .unwrap();
        let remaining: i64 =
            sqlx::query_scalar("SELECT count(*) FROM processing_stage_results WHERE job_id = $1")
                .bind(job.0)
                .fetch_one(store.pool())
                .await
                .unwrap();
        assert_eq!(remaining, 0);
    }

    #[tokio::test]
    async fn claim_respects_queue_partition_and_priority() {
        let (_guard, store, _db_lock) = store().await;
        let audio = AudioObject {
            id: AudioObjectId::new(),
            destination: "local".into(),
            object_key: format!("{}.wav", Uuid::new_v4()),
            media_type: "audio/wav".into(),
            size_bytes: 4,
        };
        store.create_audio(owner(), &audio).await.unwrap();
        let normal = store
            .create_job_in(owner(), audio.id, serde_json::json!({}), "default", 0)
            .await
            .unwrap();
        let urgent = store
            .create_job_in(owner(), audio.id, serde_json::json!({}), "default", 2)
            .await
            .unwrap();
        let premium = store
            .create_job_in(owner(), audio.id, serde_json::json!({}), "premium", 0)
            .await
            .unwrap();
        let first = store
            .claim_from(
                "worker",
                &[WorkKind::Transcribe],
                &["default".into()],
                Duration::from_secs(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.job_id, urgent);
        let second = store
            .claim_from(
                "worker",
                &[WorkKind::Transcribe],
                &["default".into()],
                Duration::from_secs(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.job_id, normal);
        assert!(
            store
                .claim_from(
                    "worker",
                    &[WorkKind::Transcribe],
                    &["default".into()],
                    Duration::from_secs(30),
                )
                .await
                .unwrap()
                .is_none()
        );
        let third = store
            .claim_from(
                "worker",
                &[WorkKind::Transcribe],
                &["premium".into()],
                Duration::from_secs(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(third.job_id, premium);
    }

    #[tokio::test]
    async fn aging_prevents_priority_zero_recordings_from_starving() {
        let (_guard, store, _db_lock) = store().await;
        let audio = AudioObject {
            id: AudioObjectId::new(),
            destination: "local".into(),
            object_key: format!("{}.wav", Uuid::new_v4()),
            media_type: "audio/wav".into(),
            size_bytes: 4,
        };
        store.create_audio(owner(), &audio).await.unwrap();
        let old_recording = store
            .create_job_in(owner(), audio.id, serde_json::json!({}), "recordings", 0)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE work_items SET available_at = now() - interval '3 seconds' WHERE job_id = $1",
        )
        .bind(old_recording.0)
        .execute(store.pool())
        .await
        .unwrap();
        for _ in 0..3 {
            store
                .create_job_in(owner(), audio.id, serde_json::json!({}), "live-final", 2)
                .await
                .unwrap();
        }
        let queues = vec!["recordings".to_owned(), "live-final".to_owned()];
        let first = store
            .claim_from(
                "worker",
                &[WorkKind::Transcribe],
                &queues,
                Duration::from_secs(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.job_id, old_recording);
        assert_eq!(first.queue, "recordings");
        assert!(first.wait >= Duration::from_secs(2));

        let second = store
            .claim_from(
                "worker",
                &[WorkKind::Transcribe],
                &queues,
                Duration::from_secs(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.queue, "live-final");
    }

    #[tokio::test]
    async fn aged_priority_zero_beats_sustained_aged_priority_two_backlog() {
        let (_guard, store, _db_lock) = store().await;
        let audio = AudioObject {
            id: AudioObjectId::new(),
            destination: "local".into(),
            object_key: format!("{}.wav", Uuid::new_v4()),
            media_type: "audio/wav".into(),
            size_bytes: 4,
        };
        store.create_audio(owner(), &audio).await.unwrap();
        let aged_recording = store
            .create_job_in(owner(), audio.id, serde_json::json!({}), "recordings", 0)
            .await
            .unwrap();
        let mut aged_live = Vec::new();
        for _ in 0..5 {
            aged_live.push(
                store
                    .create_job_in(owner(), audio.id, serde_json::json!({}), "live-final", 2)
                    .await
                    .unwrap(),
            );
        }
        sqlx::query(
            "UPDATE work_items SET available_at = now() - interval '120 seconds', \
             created_at = now() - interval '120 seconds' WHERE job_id = ANY($1)",
        )
        .bind(
            std::iter::once(aged_recording.0)
                .chain(aged_live.iter().map(|job| job.0))
                .collect::<Vec<_>>(),
        )
        .execute(store.pool())
        .await
        .unwrap();
        let queues = vec!["recordings".to_owned(), "live-final".to_owned()];
        let claimed = store
            .claim_from(
                "worker",
                &[WorkKind::Transcribe],
                &queues,
                Duration::from_secs(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claimed.job_id, aged_recording);
    }

    fn test_utterance(index: u64) -> sap_domain::Utterance {
        let id = Uuid::new_v4();
        sap_domain::Utterance {
            id,
            start_ms: index * 1_000,
            end_ms: index * 1_000 + 900,
            text: "hello".into(),
            speaker: None,
            words: Vec::new(),
            agreement_score: None,
            confidence_score: None,
            flagged_for_review: false,
            flag_reasons: Vec::new(),
            contested_spans: Vec::new(),
            keyterms: Vec::new(),
            echo: None,
            language: None,
            language_confidence: None,
            language_source: None,
        }
    }

    async fn closed_recording_job(store: &Store, source: RecordingSource) -> JobId {
        let session = store
            .create_session(
                owner(),
                "local",
                DraftMode::Server,
                "audio/wav",
                serde_json::json!({}),
            )
            .await
            .unwrap();
        store
            .create_recording(owner(), session, source, None, Some(5), None)
            .await
            .unwrap();
        store
            .add_session_chunk(owner(), session, 0, 0, 0, "chunk-0", 5)
            .await
            .unwrap();
        store.close_session(owner(), session).await.unwrap()[0]
    }

    #[tokio::test]
    async fn recording_sources_route_to_priority_queues_and_shared_final_pass() {
        let (_guard, store, _db_lock) = store().await;
        let upload_job = closed_recording_job(&store, RecordingSource::Upload).await;
        let live_job = closed_recording_job(&store, RecordingSource::Live).await;
        let (upload_queue, upload_priority): (String, i16) = sqlx::query_as(
            "SELECT queue, priority FROM work_items WHERE job_id = $1 AND kind = 'assemble_session'",
        )
        .bind(upload_job.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        let (live_queue, live_priority): (String, i16) = sqlx::query_as(
            "SELECT queue, priority FROM work_items WHERE job_id = $1 AND kind = 'assemble_session'",
        )
        .bind(live_job.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!((upload_queue.as_str(), upload_priority), ("recordings", 0));
        assert_eq!((live_queue.as_str(), live_priority), ("live-final", 2));

        let queues = vec!["recordings".to_owned(), "live-final".to_owned()];
        let first = store
            .claim_from(
                "worker",
                &[WorkKind::AssembleSession],
                &queues,
                Duration::from_secs(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.job_id, live_job);
        assert_eq!(first.queue, "live-final");
        store
            .complete_assembly(
                &first,
                &AudioObject {
                    id: AudioObjectId::new(),
                    destination: "local".into(),
                    object_key: format!("{}.wav", Uuid::new_v4()),
                    media_type: "audio/wav".into(),
                    size_bytes: 5,
                },
            )
            .await
            .unwrap();
        let second = store
            .claim_from(
                "worker",
                &[WorkKind::AssembleSession],
                &queues,
                Duration::from_secs(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.job_id, upload_job);
        assert_eq!(second.queue, "recordings");
        store
            .complete_assembly(
                &second,
                &AudioObject {
                    id: AudioObjectId::new(),
                    destination: "local".into(),
                    object_key: format!("{}.wav", Uuid::new_v4()),
                    media_type: "audio/wav".into(),
                    size_bytes: 5,
                },
            )
            .await
            .unwrap();

        let transcribe = store
            .claim_from(
                "worker",
                &[WorkKind::Transcribe],
                &queues,
                Duration::from_secs(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(transcribe.job_id, live_job);
        assert_eq!(transcribe.queue, "live-final");
        let (kind, queue, priority): (String, String, i16) = sqlx::query_as(
            "SELECT kind, queue, priority FROM work_items WHERE job_id = $1 AND kind = 'transcribe'",
        )
        .bind(live_job.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(
            (kind.as_str(), queue.as_str(), priority),
            ("transcribe", "live-final", 2)
        );
        let upload_successor: (String, i16) = sqlx::query_as(
            "SELECT queue, priority FROM work_items WHERE job_id = $1 AND kind = 'transcribe'",
        )
        .bind(upload_job.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(
            (upload_successor.0.as_str(), upload_successor.1),
            ("recordings", 0)
        );
    }

    #[tokio::test]
    async fn queue_depths_and_correction_counts_report_pending_work() {
        let (_guard, store, _db_lock) = store().await;
        let audio = AudioObject {
            id: AudioObjectId::new(),
            destination: "local".into(),
            object_key: format!("{}.wav", Uuid::new_v4()),
            media_type: "audio/wav".into(),
            size_bytes: 4,
        };
        store.create_audio(owner(), &audio).await.unwrap();
        let _recording = store
            .create_job_in(owner(), audio.id, serde_json::json!({}), "recordings", 0)
            .await
            .unwrap();
        let _final = store
            .create_job_in(owner(), audio.id, serde_json::json!({}), "live-final", 2)
            .await
            .unwrap();
        let depths = store.work_queue_depths().await.unwrap();
        assert_eq!(depths.get("recordings"), Some(&1));
        assert_eq!(depths.get("live-final"), Some(&1));

        let session = store
            .create_session(
                owner(),
                "local",
                DraftMode::Server,
                "audio/wav",
                serde_json::json!({
                    "rolling_correction": {
                        "enabled": true,
                        "mode": "turn_count",
                        "turn_count": 5
                    }
                }),
            )
            .await
            .unwrap();
        store
            .create_recording(owner(), session, RecordingSource::Live, None, None, None)
            .await
            .unwrap();
        let turns: Vec<_> = (0..5).map(test_utterance).collect();
        let outcome = store
            .record_live_turns_limited(owner(), session, &turns, None)
            .await
            .unwrap();
        assert_eq!(outcome.windows.len(), 1);
        assert_eq!(outcome.skipped, 0);
        let counts = store.correction_window_counts().await.unwrap();
        assert_eq!(counts.pending, 1);
        assert_eq!(counts.running, 0);
        let claimed = store
            .claim_correction_window("worker", Duration::from_secs(30))
            .await
            .unwrap()
            .unwrap();
        let counts = store.correction_window_counts().await.unwrap();
        assert_eq!(counts.pending, 0);
        assert_eq!(counts.running, 1);
        store
            .skip_correction_window(claimed.id, "worker", "too late")
            .await
            .unwrap();
        let status: String =
            sqlx::query_scalar("SELECT status FROM correction_windows WHERE id = $1")
                .bind(claimed.id)
                .fetch_one(store.pool())
                .await
                .unwrap();
        assert_eq!(status, "skipped");
    }

    #[tokio::test]
    async fn correction_capacity_limit_skips_new_windows_with_reason() {
        let (_guard, store, _db_lock) = store().await;
        let session = store
            .create_session(
                owner(),
                "local",
                DraftMode::Server,
                "audio/wav",
                serde_json::json!({
                    "rolling_correction": {
                        "enabled": true,
                        "mode": "turn_count",
                        "turn_count": 5
                    }
                }),
            )
            .await
            .unwrap();
        store
            .create_recording(owner(), session, RecordingSource::Live, None, None, None)
            .await
            .unwrap();
        let first_turns: Vec<_> = (0..5).map(test_utterance).collect();
        let second_turns: Vec<_> = (5..10).map(test_utterance).collect();
        let first = store
            .record_live_turns_limited(owner(), session, &first_turns, Some(1))
            .await
            .unwrap();
        assert_eq!(first.windows.len(), 1);
        assert_eq!(first.skipped, 0);
        let second = store
            .record_live_turns_limited(owner(), session, &second_turns, Some(1))
            .await
            .unwrap();
        assert!(second.windows.is_empty());
        assert_eq!(second.skipped, 1);
        let rows: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT status, last_error FROM correction_windows ORDER BY created_at, id",
        )
        .fetch_all(store.pool())
        .await
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, "pending");
        assert_eq!(rows[1].0, "skipped");
        assert!(
            rows[1]
                .1
                .as_deref()
                .is_some_and(|reason| reason.contains("capacity"))
        );
    }

    #[tokio::test]
    async fn claimed_correction_window_reports_age() {
        let (_guard, store, _db_lock) = store().await;
        let session = store
            .create_session(
                owner(),
                "local",
                DraftMode::Server,
                "audio/wav",
                serde_json::json!({
                    "rolling_correction": {
                        "enabled": true,
                        "mode": "turn_count",
                        "turn_count": 5
                    }
                }),
            )
            .await
            .unwrap();
        store
            .create_recording(owner(), session, RecordingSource::Live, None, None, None)
            .await
            .unwrap();
        let turns: Vec<_> = (0..5).map(test_utterance).collect();
        let outcome = store
            .record_live_turns_limited(owner(), session, &turns, None)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE correction_windows SET created_at = now() - interval '10 seconds' WHERE id = $1",
        )
        .bind(outcome.windows[0])
        .execute(store.pool())
        .await
        .unwrap();
        let claimed = store
            .claim_correction_window("worker", Duration::from_secs(30))
            .await
            .unwrap()
            .unwrap();
        assert!(claimed.age_ms >= 9_000, "age_ms was {}", claimed.age_ms);
    }

    async fn session_with_succeeded_audio(
        store: &Store,
        source: RecordingSource,
    ) -> (SessionId, sap_domain::JobId) {
        let session = store
            .create_session(
                owner(),
                "local",
                DraftMode::Server,
                "audio/wav",
                serde_json::json!({}),
            )
            .await
            .unwrap();
        store
            .create_recording(owner(), session, source, None, None, None)
            .await
            .unwrap();
        let audio = AudioObject {
            id: AudioObjectId::new(),
            destination: "local".into(),
            object_key: format!("{}.wav", Uuid::new_v4()),
            media_type: "audio/wav".into(),
            size_bytes: 4,
        };
        store.create_audio(owner(), &audio).await.unwrap();
        sqlx::query("UPDATE sessions SET status = 'closed', closed_at = now() WHERE id = $1")
            .bind(session.0)
            .execute(store.pool())
            .await
            .unwrap();
        let job_id = sap_domain::JobId::new();
        sqlx::query(
            "INSERT INTO jobs (id, audio_id, status, tenant_id, app_id) \
             VALUES ($1, $2, 'succeeded', $3, $4)",
        )
        .bind(job_id.0)
        .bind(audio.id.0)
        .bind(owner().tenant_id.0)
        .bind(owner().app_id.0)
        .execute(store.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO session_jobs \
             (session_id, stream_id, channel_index, job_id, tenant_id, app_id) \
             VALUES ($1, 0, 0, $2, $3, $4)",
        )
        .bind(session.0)
        .bind(job_id.0)
        .bind(owner().tenant_id.0)
        .bind(owner().app_id.0)
        .execute(store.pool())
        .await
        .unwrap();
        (session, job_id)
    }

    #[tokio::test]
    async fn transcription_retry_uses_source_priority_queue_defaults() {
        let (_guard, store, _db_lock) = store().await;
        let (upload_session, _) =
            session_with_succeeded_audio(&store, RecordingSource::Upload).await;
        let (live_session, _) = session_with_succeeded_audio(&store, RecordingSource::Live).await;
        let upload_jobs = store
            .create_session_transcription_jobs(owner(), upload_session, &serde_json::json!({}))
            .await
            .unwrap();
        let live_jobs = store
            .create_session_transcription_jobs(owner(), live_session, &serde_json::json!({}))
            .await
            .unwrap();
        let (upload_queue, upload_priority): (String, i16) =
            sqlx::query_as("SELECT queue, priority FROM jobs WHERE id = $1")
                .bind(upload_jobs[0].0)
                .fetch_one(store.pool())
                .await
                .unwrap();
        let (live_queue, live_priority): (String, i16) =
            sqlx::query_as("SELECT queue, priority FROM jobs WHERE id = $1")
                .bind(live_jobs[0].0)
                .fetch_one(store.pool())
                .await
                .unwrap();
        assert_eq!((upload_queue.as_str(), upload_priority), ("recordings", 0));
        assert_eq!((live_queue.as_str(), live_priority), ("live-final", 2));
    }

    async fn correction_session(store: &Store, owner: ResourceOwner) -> SessionId {
        let session = store
            .create_session(
                owner,
                "local",
                DraftMode::Server,
                "audio/wav",
                serde_json::json!({
                    "rolling_correction": {
                        "enabled": true,
                        "mode": "turn_count",
                        "turn_count": 5
                    }
                }),
            )
            .await
            .unwrap();
        store
            .create_recording(owner, session, RecordingSource::Live, None, None, None)
            .await
            .unwrap();
        session
    }

    #[tokio::test]
    async fn expired_exhausted_correction_window_is_failed_and_removed_from_counts() {
        let (_guard, store, _db_lock) = store().await;
        let session = correction_session(&store, owner()).await;
        let turns: Vec<_> = (0..5).map(test_utterance).collect();
        let outcome = store
            .record_live_turns_limited(owner(), session, &turns, None)
            .await
            .unwrap();
        let window_id = outcome.windows[0];
        sqlx::query(
            "UPDATE correction_windows SET status = 'leased', lease_owner = 'dead', \
             lease_expires_at = now() - interval '1 second', attempts = max_attempts \
             WHERE id = $1",
        )
        .bind(window_id)
        .execute(store.pool())
        .await
        .unwrap();
        let counts = store.correction_window_counts().await.unwrap();
        assert_eq!(counts.pending, 0);
        assert_eq!(counts.running, 0);
        assert!(
            store
                .claim_correction_window("live", Duration::from_secs(10))
                .await
                .unwrap()
                .is_none()
        );
        let (status, error): (String, Option<String>) =
            sqlx::query_as("SELECT status, last_error FROM correction_windows WHERE id = $1")
                .bind(window_id)
                .fetch_one(store.pool())
                .await
                .unwrap();
        assert_eq!(status, "failed");
        assert!(
            error
                .as_deref()
                .is_some_and(|reason| reason.contains("exhausted"))
        );
    }

    #[tokio::test]
    async fn correction_capacity_is_scoped_per_tenant_app() {
        let (_guard, store, _db_lock) = store().await;
        let tenant = sap_domain::TenantId::new();
        store
            .create_tenant(tenant, &format!("t-{}", Uuid::new_v4()))
            .await
            .unwrap();
        let app = sap_domain::AppId::new();
        store
            .create_app(app, tenant, &format!("a-{}", Uuid::new_v4()))
            .await
            .unwrap();
        let other_owner = ResourceOwner {
            tenant_id: tenant,
            app_id: app,
        };
        let first_session = correction_session(&store, owner()).await;
        let turns: Vec<_> = (0..5).map(test_utterance).collect();
        let first = store
            .record_live_turns_limited(owner(), first_session, &turns, Some(1))
            .await
            .unwrap();
        assert_eq!(first.windows.len(), 1);
        let second_session = correction_session(&store, other_owner).await;
        let other_turns: Vec<_> = (5..10).map(test_utterance).collect();
        let second = store
            .record_live_turns_limited(other_owner, second_session, &other_turns, Some(1))
            .await
            .unwrap();
        assert_eq!(second.windows.len(), 1);
        assert_eq!(second.skipped, 0);
    }

    #[tokio::test]
    async fn recording_retry_rejects_active_run_and_emits_status_events() {
        let (_guard, store, _db_lock) = store().await;
        let session = store
            .create_session(
                owner(),
                "local",
                DraftMode::Server,
                "audio/wav",
                serde_json::json!({}),
            )
            .await
            .unwrap();
        let recording = store
            .create_recording(
                owner(),
                session,
                RecordingSource::Upload,
                None,
                Some(5),
                None,
            )
            .await
            .unwrap();
        store
            .add_session_chunk(owner(), session, 0, 0, 0, "chunk-0", 5)
            .await
            .unwrap();
        let job = store.close_session(owner(), session).await.unwrap()[0];
        assert!(matches!(
            store
                .create_session_transcription_jobs(owner(), session, &serde_json::json!({}))
                .await,
            Err(StoreError::Validation(_))
        ));

        let assembly = store
            .claim(
                "worker",
                &[WorkKind::AssembleSession],
                Duration::from_secs(30),
            )
            .await
            .unwrap()
            .unwrap();
        store
            .complete_assembly(
                &assembly,
                &AudioObject {
                    id: AudioObjectId::new(),
                    destination: "local".into(),
                    object_key: format!("{}.wav", Uuid::new_v4()),
                    media_type: "audio/wav".into(),
                    size_bytes: 5,
                },
            )
            .await
            .unwrap();
        let transcribe = store
            .claim("worker", &[WorkKind::Transcribe], Duration::from_secs(30))
            .await
            .unwrap()
            .unwrap();
        store
            .complete_transcription(
                &transcribe,
                &Transcript {
                    invented_text_removed: Default::default(),
                    skipped_audio_ms: 0,
                    speech_disagreements: Vec::new(),
                    second_check_model_ms: None,
                    language_evidence: None,
                    status: sap_domain::TranscriptStatus::Final,
                    language: Some("en".into()),
                    utterances: Vec::new(),
                    model_provenance: Vec::new(),
                    skipped_speaker_ids: Vec::new(),
                    warnings: Vec::new(),
                    languages: Vec::new(),
                },
            )
            .await
            .unwrap();
        let events = store
            .list_recording_events(owner(), recording, 0, 100)
            .await
            .unwrap();
        assert!(
            events.iter().any(|event| {
                event.event_type == "status" && event.payload["status"] == "ready"
            })
        );
        let retry = store
            .create_session_transcription_jobs(owner(), session, &serde_json::json!({}))
            .await
            .unwrap();
        assert_eq!(retry.len(), 1);
        assert!(matches!(
            store
                .create_session_transcription_jobs(owner(), session, &serde_json::json!({}))
                .await,
            Err(StoreError::Validation(_))
        ));
        let duplicate = sqlx::query(
            "INSERT INTO transcripts \
             (id, job_id, session_id, status, content, stream_id, channel_index, \
              tenant_id, app_id) \
             VALUES ($1, $2, $3, 'final', '{}'::jsonb, 0, 0, $4, $5)",
        )
        .bind(Uuid::new_v4())
        .bind(retry[0].0)
        .bind(session.0)
        .bind(owner().tenant_id.0)
        .bind(owner().app_id.0)
        .execute(store.pool())
        .await;
        assert!(
            duplicate.is_err(),
            "duplicate current final must be rejected"
        );
        let transcribe_again = store
            .claim("worker", &[WorkKind::Transcribe], Duration::from_secs(30))
            .await
            .unwrap()
            .unwrap();
        store
            .complete_transcription(
                &transcribe_again,
                &Transcript {
                    invented_text_removed: Default::default(),
                    skipped_audio_ms: 0,
                    speech_disagreements: Vec::new(),
                    second_check_model_ms: None,
                    language_evidence: None,
                    status: sap_domain::TranscriptStatus::Final,
                    language: Some("new".into()),
                    utterances: Vec::new(),
                    model_provenance: Vec::new(),
                    skipped_speaker_ids: Vec::new(),
                    warnings: Vec::new(),
                    languages: Vec::new(),
                },
            )
            .await
            .unwrap();
        let current = store
            .get_session_transcript(owner(), session)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(current.language.as_deref(), Some("new"));
        assert!(store.get_job(owner(), job).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn recording_failure_emits_terminal_status_event() {
        let (_guard, store, _db_lock) = store().await;
        let session = store
            .create_session(
                owner(),
                "local",
                DraftMode::Server,
                "audio/wav",
                serde_json::json!({}),
            )
            .await
            .unwrap();
        let recording = store
            .create_recording(
                owner(),
                session,
                RecordingSource::Upload,
                None,
                Some(5),
                None,
            )
            .await
            .unwrap();
        store
            .add_session_chunk(owner(), session, 0, 0, 0, "chunk-0", 5)
            .await
            .unwrap();
        store.close_session(owner(), session).await.unwrap();
        for attempt in 1..=3 {
            let claim = store
                .claim(
                    "worker",
                    &[WorkKind::AssembleSession],
                    Duration::from_secs(30),
                )
                .await
                .unwrap()
                .unwrap();
            let outcome = store
                .fail(&claim, "assembly failed", Duration::ZERO)
                .await
                .unwrap();
            assert_eq!(
                outcome,
                if attempt == 3 {
                    FailureOutcome::Failed
                } else {
                    FailureOutcome::RetryScheduled
                }
            );
        }
        let events = store
            .list_recording_events(owner(), recording, 0, 100)
            .await
            .unwrap();
        assert!(
            events.iter().any(|event| {
                event.event_type == "status" && event.payload["status"] == "failed"
            })
        );
    }

    #[tokio::test]
    async fn session_audio_cache_roundtrips_owner_scoped_and_returns_deletion_keys() {
        let (_guard, store, _db_lock) = store().await;
        let owner = owner();
        let session = store
            .create_session(
                owner,
                "local",
                DraftMode::Server,
                "audio/webm",
                serde_json::json!({}),
            )
            .await
            .unwrap();
        store
            .set_session_user_ref(owner, session, "patient-ref")
            .await
            .unwrap();
        let recording = store
            .create_recording(owner, session, RecordingSource::Live, None, None, None)
            .await
            .unwrap();
        assert!(
            store
                .add_session_audio_cache_segment(
                    owner,
                    session,
                    0,
                    0,
                    0,
                    16_000,
                    "sessions/cache/0.pcm",
                    32_000,
                )
                .await
                .unwrap()
        );
        // Upserting the same start sample updates the segment instead of duplicating it.
        assert!(
            store
                .add_session_audio_cache_segment(
                    owner,
                    session,
                    0,
                    0,
                    0,
                    8_000,
                    "sessions/cache/0.pcm",
                    16_000,
                )
                .await
                .unwrap()
        );
        let segments = store
            .list_session_audio_cache(owner, session)
            .await
            .unwrap();
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].start_sample, 0);
        assert_eq!(segments[0].end_sample, 8_000);
        assert_eq!(segments[0].object_key, "sessions/cache/0.pcm");
        let user_ref: Option<String> =
            sqlx::query_scalar("SELECT user_ref FROM session_audio_cache WHERE session_id = $1")
                .bind(session.0)
                .fetch_one(store.pool())
                .await
                .unwrap();
        assert_eq!(user_ref.as_deref(), Some("patient-ref"));
        let other_owner = ResourceOwner {
            tenant_id: owner.tenant_id,
            app_id: sap_domain::AppId(Uuid::from_u128(99)),
        };
        assert!(
            store
                .list_session_audio_cache(other_owner, session)
                .await
                .unwrap()
                .is_empty()
        );

        let deletion = store
            .delete_recording(owner, recording)
            .await
            .unwrap()
            .expect("recording deleted");
        assert_eq!(
            deletion.chunk_keys,
            vec![("local".to_owned(), "sessions/cache/0.pcm".to_owned())]
        );
        assert!(
            store
                .list_session_audio_cache(owner, session)
                .await
                .unwrap()
                .is_empty()
        );

        let second = store
            .create_session(
                owner,
                "local",
                DraftMode::Server,
                "audio/wav",
                serde_json::json!({}),
            )
            .await
            .unwrap();
        store
            .add_session_audio_cache_segment(
                owner,
                second,
                0,
                0,
                0,
                1_000,
                "sessions/second.pcm",
                2_000,
            )
            .await
            .unwrap();
        let deleted_session = store
            .delete_session(owner, second)
            .await
            .unwrap()
            .expect("session deleted");
        assert_eq!(deleted_session.destination, "local");
        assert_eq!(
            deleted_session.object_keys,
            vec!["sessions/second.pcm".to_owned()]
        );
    }

    #[tokio::test]
    async fn retention_deletes_recording_session_atomically() {
        let (_guard, store, _db_lock) = store().await;
        let session = store
            .create_session(
                owner(),
                "local",
                DraftMode::Server,
                "audio/wav",
                serde_json::json!({}),
            )
            .await
            .unwrap();
        let recording = store
            .create_recording(
                owner(),
                session,
                RecordingSource::Upload,
                None,
                Some(5),
                None,
            )
            .await
            .unwrap();
        store
            .add_session_chunk(owner(), session, 0, 0, 0, "chunk-0", 5)
            .await
            .unwrap();
        store
            .add_session_audio_cache_segment(
                owner(),
                session,
                0,
                0,
                0,
                8_000,
                "sessions/cache-retained.pcm",
                16_000,
            )
            .await
            .unwrap();
        let job = store.close_session(owner(), session).await.unwrap()[0];
        let assembly = store
            .claim(
                "worker",
                &[WorkKind::AssembleSession],
                Duration::from_secs(30),
            )
            .await
            .unwrap()
            .unwrap();
        store
            .complete_assembly(
                &assembly,
                &AudioObject {
                    id: AudioObjectId::new(),
                    destination: "local".into(),
                    object_key: format!("{}.wav", Uuid::new_v4()),
                    media_type: "audio/wav".into(),
                    size_bytes: 5,
                },
            )
            .await
            .unwrap();
        let transcribe = store
            .claim("worker", &[WorkKind::Transcribe], Duration::from_secs(30))
            .await
            .unwrap()
            .unwrap();
        store
            .complete_transcription(
                &transcribe,
                &Transcript {
                    invented_text_removed: Default::default(),
                    skipped_audio_ms: 0,
                    speech_disagreements: Vec::new(),
                    second_check_model_ms: None,
                    language_evidence: None,
                    status: sap_domain::TranscriptStatus::Final,
                    language: Some("en".into()),
                    utterances: Vec::new(),
                    model_provenance: Vec::new(),
                    skipped_speaker_ids: Vec::new(),
                    warnings: Vec::new(),
                    languages: Vec::new(),
                },
            )
            .await
            .unwrap();
        sqlx::query("UPDATE jobs SET updated_at = now() - interval '1 day' WHERE session_id = $1")
            .bind(session.0)
            .execute(store.pool())
            .await
            .unwrap();
        let pruned = store
            .prune_finished_jobs(Duration::from_secs(3600))
            .await
            .unwrap();
        assert!(
            store
                .get_recording(owner(), recording)
                .await
                .unwrap()
                .is_none()
        );
        assert!(store.get_session(owner(), session).await.unwrap().is_none());
        assert!(store.get_job(owner(), job).await.unwrap().is_none());
        assert_eq!(pruned.audio.len(), 1);
        assert!(pruned.chunk_keys.is_empty());
    }

    #[tokio::test]
    async fn delete_recording_collects_late_cache_key_after_locking_session() {
        let (_guard, store, _db_lock) = store().await;
        let session = store
            .create_session(
                owner(),
                "local",
                DraftMode::Server,
                "audio/webm",
                serde_json::json!({}),
            )
            .await
            .unwrap();
        let recording = store
            .create_recording(owner(), session, RecordingSource::Live, None, None, None)
            .await
            .unwrap();
        let mut tx = store.pool().begin().await.unwrap();
        sqlx::query("SELECT id FROM sessions WHERE id = $1 FOR UPDATE")
            .bind(session.0)
            .execute(&mut *tx)
            .await
            .unwrap();
        let deletion_store = store.clone();
        let deletion =
            tokio::spawn(async move { deletion_store.delete_recording(owner(), recording).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !deletion.is_finished(),
            "delete_recording must wait for the session lock before collecting cache keys"
        );
        sqlx::query(
            "INSERT INTO session_audio_cache \
             (session_id, stream_id, channel_index, start_sample, end_sample, object_key, \
              size_bytes, tenant_id, app_id) \
             VALUES ($1, 0, 0, 0, 8000, 'late-cache.pcm', 16000, $2, $3)",
        )
        .bind(session.0)
        .bind(owner().tenant_id.0)
        .bind(owner().app_id.0)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let deletion = deletion.await.unwrap().unwrap().unwrap();
        assert_eq!(
            deletion.chunk_keys,
            vec![("local".to_owned(), "late-cache.pcm".to_owned())]
        );
    }

    #[tokio::test]
    async fn complete_assembly_deletes_track_audio_cache_and_returns_keys() {
        let (_guard, store, _db_lock) = store().await;
        let session = store
            .create_session(
                owner(),
                "local",
                DraftMode::Server,
                "audio/webm",
                serde_json::json!({}),
            )
            .await
            .unwrap();
        store
            .add_session_chunk(owner(), session, 0, 0, 0, "chunk-0", 5)
            .await
            .unwrap();
        store
            .add_session_audio_cache_segment(
                owner(),
                session,
                0,
                0,
                0,
                8_000,
                "cache-track-0a.pcm",
                16_000,
            )
            .await
            .unwrap();
        store
            .add_session_audio_cache_segment(
                owner(),
                session,
                0,
                0,
                8_000,
                16_000,
                "cache-track-0b.pcm",
                16_000,
            )
            .await
            .unwrap();
        store
            .add_session_audio_cache_segment(
                owner(),
                session,
                1,
                0,
                0,
                8_000,
                "cache-track-1.pcm",
                16_000,
            )
            .await
            .unwrap();
        store.close_session(owner(), session).await.unwrap();
        let assembly = store
            .claim(
                "worker",
                &[WorkKind::AssembleSession],
                Duration::from_secs(30),
            )
            .await
            .unwrap()
            .unwrap();
        let completion = store
            .complete_assembly(
                &assembly,
                &AudioObject {
                    id: AudioObjectId::new(),
                    destination: "local".into(),
                    object_key: format!("{}.wav", Uuid::new_v4()),
                    media_type: "audio/wav".into(),
                    size_bytes: 5,
                },
            )
            .await
            .unwrap();
        let mut deleted = completion.deleted_object_keys;
        deleted.sort();
        assert_eq!(
            deleted,
            vec![
                "cache-track-0a.pcm".to_owned(),
                "cache-track-0b.pcm".to_owned()
            ]
        );
        let remaining = store
            .list_session_audio_cache(owner(), session)
            .await
            .unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].object_key, "cache-track-1.pcm");
    }

    #[tokio::test]
    async fn session_audio_cache_accounts_stored_bytes_quota() {
        let (_guard, store, _db_lock) = store().await;
        let suffix = Uuid::new_v4();
        let tenant = sap_domain::TenantId::new();
        let app = sap_domain::AppId::new();
        store
            .create_tenant(tenant, &format!("cache-quota-{suffix}"))
            .await
            .unwrap();
        store
            .create_app(app, tenant, &format!("cache-quota-{suffix}"))
            .await
            .unwrap();
        let owner = ResourceOwner {
            tenant_id: tenant,
            app_id: app,
        };
        store
            .set_quota_policy(tenant, "tenant", &tenant.to_string(), "stored_bytes", 10)
            .await
            .unwrap();
        let session = store
            .create_session(
                owner,
                "local",
                DraftMode::Server,
                "audio/webm",
                serde_json::json!({}),
            )
            .await
            .unwrap();
        assert!(
            store
                .add_session_audio_cache_segment(owner, session, 0, 0, 0, 1_000, "cache-a.pcm", 6,)
                .await
                .unwrap()
        );
        let error = store
            .add_session_audio_cache_segment(owner, session, 0, 0, 1_000, 2_000, "cache-b.pcm", 5)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("quota_exceeded:stored_bytes"));
        let used: i64 = sqlx::query_scalar(
            "SELECT used FROM quota_usage \
             WHERE tenant_id = $1 AND scope_kind = 'tenant' AND scope_id = $2 \
               AND dimension = 'stored_bytes' AND window_start = to_timestamp(0)",
        )
        .bind(tenant.0)
        .bind(tenant.to_string())
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(used, 6);
    }

    async fn assemble_and_transcribe_track(
        store: &Store,
        track: (u16, u16),
        transcript: &Transcript,
    ) {
        let assembly = store
            .claim(
                "worker",
                &[WorkKind::AssembleSession],
                Duration::from_secs(30),
            )
            .await
            .unwrap()
            .expect("assembly claim");
        let stream = u16::try_from(assembly.input["stream_id"].as_u64().unwrap()).unwrap();
        let channel = u16::try_from(assembly.input["channel_index"].as_u64().unwrap()).unwrap();
        assert_eq!((stream, channel), track);
        store
            .complete_assembly(
                &assembly,
                &AudioObject {
                    id: AudioObjectId::new(),
                    destination: "local".into(),
                    object_key: format!("{}.wav", Uuid::new_v4()),
                    media_type: "audio/wav".into(),
                    size_bytes: 5,
                },
            )
            .await
            .unwrap();
        let transcribe = store
            .claim("worker", &[WorkKind::Transcribe], Duration::from_secs(30))
            .await
            .unwrap()
            .expect("transcribe claim");
        store
            .complete_transcription(&transcribe, transcript)
            .await
            .unwrap();
    }

    fn final_transcript(language: &str) -> Transcript {
        Transcript {
            language_evidence: None,
            status: sap_domain::TranscriptStatus::Final,
            language: Some(language.into()),
            utterances: Vec::new(),
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            languages: Vec::new(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            invented_text_removed: Default::default(),
        }
    }

    #[tokio::test]
    async fn track_echo_schedules_only_after_both_declared_tracks_are_final() {
        let (_guard, store, _db_lock) = store().await;
        let local = sap_domain::TrackRef {
            stream_id: 0,
            channel_index: 0,
        };
        let remote = sap_domain::TrackRef {
            stream_id: 0,
            channel_index: 1,
        };
        let relationships = vec![sap_domain::TrackRelationship { local, remote }];
        let session = store
            .create_session_with_relationships(
                owner(),
                "local",
                DraftMode::Server,
                "audio/wav",
                serde_json::json!({}),
                &relationships,
            )
            .await
            .unwrap();
        assert_eq!(
            store
                .get_session(owner(), session)
                .await
                .unwrap()
                .unwrap()
                .track_relationships,
            relationships
        );
        let recording = store
            .create_recording(
                owner(),
                session,
                RecordingSource::Upload,
                None,
                Some(8),
                None,
            )
            .await
            .unwrap();
        for (stream, channel) in [(0, 0), (0, 1)] {
            store
                .add_session_chunk(owner(), session, stream, channel, 0, "chunk", 4)
                .await
                .unwrap();
        }
        store.close_session(owner(), session).await.unwrap();
        assemble_and_transcribe_track(&store, (0, 0), &final_transcript("local")).await;
        let pending_echo: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM work_items WHERE kind = 'track_echo' AND status = 'pending'",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(pending_echo, 0, "one track is not enough");
        assemble_and_transcribe_track(&store, (0, 1), &final_transcript("remote")).await;
        let echo_jobs: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as(
            "SELECT j.id, j.quota_reservation_id FROM work_items w \
             JOIN jobs j ON j.id = w.job_id \
             WHERE w.kind = 'track_echo' AND w.status = 'pending'",
        )
        .fetch_all(store.pool())
        .await
        .unwrap();
        assert_eq!(echo_jobs.len(), 1);
        assert!(
            echo_jobs[0].1.is_none(),
            "echo post-processing is not billed"
        );
        let status: String = sqlx::query_scalar("SELECT status FROM jobs WHERE id = $1")
            .bind(echo_jobs[0].0)
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(status, "queued");
        let stored_audio: Option<Uuid> =
            sqlx::query_scalar("SELECT audio_id FROM jobs WHERE id = $1")
                .bind(echo_jobs[0].0)
                .fetch_one(store.pool())
                .await
                .unwrap();
        let webhook: Value = sqlx::query_scalar(
            "SELECT data FROM webhook_events WHERE event_type = 'job.created' \
             AND data->>'job_id' = $1",
        )
        .bind(echo_jobs[0].0.to_string())
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(
            webhook["audio_id"].as_str(),
            stored_audio.map(|id| id.to_string()).as_deref()
        );
        let events = store
            .list_recording_events(owner(), recording, 0, 100)
            .await
            .unwrap();
        assert!(
            events
                .iter()
                .all(|event| event.payload["status"] != "ready"),
            "recording stays processing until echo pass completes"
        );

        // No declaration and single-track declared relationships are both unchanged.
        for (with_relationship, tracks) in
            [(false, vec![(0_u16, 0_u16), (0, 1)]), (true, vec![(0, 0)])]
        {
            let relationships = if with_relationship {
                relationships.clone()
            } else {
                Vec::new()
            };
            let session = store
                .create_session_with_relationships(
                    owner(),
                    "local",
                    DraftMode::Server,
                    "audio/wav",
                    serde_json::json!({}),
                    &relationships,
                )
                .await
                .unwrap();
            store
                .create_recording(
                    owner(),
                    session,
                    RecordingSource::Upload,
                    None,
                    Some(8),
                    None,
                )
                .await
                .unwrap();
            for (stream, channel) in tracks {
                store
                    .add_session_chunk(owner(), session, stream, channel, 0, "chunk", 4)
                    .await
                    .unwrap();
            }
            store.close_session(owner(), session).await.unwrap();
            for track in [(0_u16, 0_u16), (0, 1)] {
                let has_chunk = sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (SELECT 1 FROM session_chunks \
                     WHERE session_id = $1 AND stream_id = $2 AND channel_index = $3)",
                )
                .bind(session.0)
                .bind(i32::from(track.0))
                .bind(i32::from(track.1))
                .fetch_one(store.pool())
                .await
                .unwrap();
                if has_chunk {
                    assemble_and_transcribe_track(&store, track, &final_transcript("t")).await;
                }
            }
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM work_items w JOIN jobs j ON j.id = w.job_id \
                 WHERE j.session_id = $1 AND w.kind = 'track_echo'",
            )
            .bind(session.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
            assert_eq!(count, 0);
        }
    }

    fn utterance(text: &str, start_ms: u64, end_ms: u64) -> sap_domain::Utterance {
        sap_domain::Utterance {
            id: Uuid::new_v4(),
            start_ms,
            end_ms,
            text: text.into(),
            speaker: None,
            words: Vec::new(),
            agreement_score: None,
            flagged_for_review: false,
            contested_spans: Vec::new(),
            keyterms: Vec::new(),
            echo: None,
            language: None,
            language_confidence: None,
            language_source: None,
            confidence_score: None,
            flag_reasons: Vec::new(),
        }
    }

    fn voiced_transcript(utterances: Vec<sap_domain::Utterance>) -> Transcript {
        Transcript {
            language_evidence: None,
            status: sap_domain::TranscriptStatus::Final,
            language: Some("en".into()),
            utterances,
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            languages: Vec::new(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            invented_text_removed: Default::default(),
        }
    }

    async fn echo_job_statuses(store: &Store, session: SessionId) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT w.status FROM work_items w JOIN jobs j ON j.id = w.job_id \
             WHERE j.session_id = $1 AND w.kind = 'track_echo' ORDER BY w.created_at, w.id",
        )
        .bind(session.0)
        .fetch_all(store.pool())
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn track_echo_retranscription_waits_for_both_current_jobs() {
        let (_guard, store, _db_lock) = store().await;
        let local = sap_domain::TrackRef {
            stream_id: 0,
            channel_index: 0,
        };
        let remote = sap_domain::TrackRef {
            stream_id: 0,
            channel_index: 1,
        };
        let relationships = vec![sap_domain::TrackRelationship { local, remote }];
        let session = store
            .create_session_with_relationships(
                owner(),
                "local",
                DraftMode::Server,
                "audio/wav",
                serde_json::json!({}),
                &relationships,
            )
            .await
            .unwrap();
        store
            .create_recording(
                owner(),
                session,
                RecordingSource::Upload,
                None,
                Some(8),
                None,
            )
            .await
            .unwrap();
        for (stream, channel) in [(0, 0), (0, 1)] {
            store
                .add_session_chunk(owner(), session, stream, channel, 0, "chunk", 4)
                .await
                .unwrap();
        }
        store.close_session(owner(), session).await.unwrap();
        assemble_and_transcribe_track(&store, (0, 0), &final_transcript("local")).await;
        assemble_and_transcribe_track(&store, (0, 1), &final_transcript("remote")).await;
        assert_eq!(
            echo_job_statuses(&store, session).await,
            vec!["pending".to_owned()]
        );
        let error = store
            .create_session_transcription_jobs(owner(), session, &serde_json::json!({}))
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("echo post-processing is still running"),
            "{error}"
        );
        sqlx::query(
            "UPDATE work_items SET status = 'succeeded' \
             WHERE kind = 'track_echo' AND job_id IN (SELECT id FROM jobs WHERE session_id = $1)",
        )
        .bind(session.0)
        .execute(store.pool())
        .await
        .unwrap();
        sqlx::query(
            "UPDATE jobs SET status = 'succeeded' \
             WHERE session_id = $1 AND id IN ( \
                 SELECT job_id FROM work_items WHERE kind = 'track_echo')",
        )
        .bind(session.0)
        .execute(store.pool())
        .await
        .unwrap();
        let jobs = store
            .create_session_transcription_jobs(owner(), session, &serde_json::json!({}))
            .await
            .unwrap();
        assert_eq!(jobs.len(), 2);
        assert_eq!(
            echo_job_statuses(&store, session).await,
            vec!["succeeded".to_owned()]
        );
        let first = store
            .claim("worker", &[WorkKind::Transcribe], Duration::from_secs(30))
            .await
            .unwrap()
            .unwrap();
        let first_track = (
            u16::try_from(first.input["stream_id"].as_u64().unwrap()).unwrap(),
            u16::try_from(first.input["channel_index"].as_u64().unwrap()).unwrap(),
        );
        assert_eq!(first_track, (0, 0));
        store
            .complete_transcription(&first, &final_transcript("local-2"))
            .await
            .unwrap();
        assert_eq!(
            echo_job_statuses(&store, session).await,
            vec!["succeeded".to_owned()],
            "one new final track must not schedule echo against the stale other track"
        );
        let second = store
            .claim("worker", &[WorkKind::Transcribe], Duration::from_secs(30))
            .await
            .unwrap()
            .unwrap();
        store
            .complete_transcription(&second, &final_transcript("remote-2"))
            .await
            .unwrap();
        assert_eq!(
            echo_job_statuses(&store, session).await,
            vec!["succeeded".to_owned(), "pending".to_owned()]
        );
    }

    #[tokio::test]
    async fn track_echo_defers_local_event_and_ready_webhook_until_applied() {
        let (_guard, store, _db_lock) = store().await;
        let local = sap_domain::TrackRef {
            stream_id: 0,
            channel_index: 0,
        };
        let remote = sap_domain::TrackRef {
            stream_id: 0,
            channel_index: 1,
        };
        let relationships = vec![sap_domain::TrackRelationship { local, remote }];
        let session = store
            .create_session_with_relationships(
                owner(),
                "local",
                DraftMode::Server,
                "audio/wav",
                serde_json::json!({}),
                &relationships,
            )
            .await
            .unwrap();
        let recording = store
            .create_recording(
                owner(),
                session,
                RecordingSource::Upload,
                None,
                Some(8),
                None,
            )
            .await
            .unwrap();
        for (stream, channel) in [(0, 0), (0, 1)] {
            store
                .add_session_chunk(owner(), session, stream, channel, 0, "chunk", 4)
                .await
                .unwrap();
        }
        store.close_session(owner(), session).await.unwrap();
        let local_transcript = voiced_transcript(vec![
            utterance("own words", 0, 300),
            utterance("echo words", 600, 1600),
        ]);
        assemble_and_transcribe_track(&store, (0, 0), &local_transcript).await;
        let local_job: Uuid = sqlx::query_scalar(
            "SELECT job_id FROM session_jobs WHERE session_id = $1 AND stream_id = 0 \
             AND channel_index = 0",
        )
        .bind(session.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        let events = store
            .list_recording_events(owner(), recording, 0, 100)
            .await
            .unwrap();
        assert!(
            events.iter().all(|event| {
                !(event.event_type == "transcript"
                    && event.payload["stream_id"] == 0
                    && event.payload["channel_index"] == 0)
            }),
            "pre-echo local transcript event must be deferred"
        );
        let ready: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM webhook_events WHERE event_type = 'transcript.ready' \
             AND data->>'job_id' = $1",
        )
        .bind(local_job.to_string())
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(
            ready, 0,
            "transcript.ready must wait for echo post-processing"
        );

        assemble_and_transcribe_track(&store, (0, 1), &final_transcript("remote")).await;
        let events = store
            .list_recording_events(owner(), recording, 0, 100)
            .await
            .unwrap();
        assert!(events.iter().all(|event| {
            !(event.event_type == "transcript"
                && event.payload["stream_id"] == 0
                && event.payload["channel_index"] == 0)
        }),);
        let ready: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM webhook_events WHERE event_type = 'transcript.ready' \
             AND data->>'job_id' = $1",
        )
        .bind(local_job.to_string())
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(ready, 0);

        let claim = store
            .claim("worker", &[WorkKind::TrackEcho], Duration::from_secs(30))
            .await
            .unwrap()
            .unwrap();
        let (transcript_id, mut transcript) = store
            .get_session_track_final_transcript(owner(), session, local)
            .await
            .unwrap()
            .unwrap();
        transcript.utterances[1].echo = Some(sap_domain::EchoInfo {
            reason: "matches delayed remote track audio and text".into(),
            delay_ms: 100,
            level_db: -12.0,
            residual_ratio: 0.05,
            text_similarity: 0.95,
        });
        store
            .apply_track_echo(&claim, local, &transcript)
            .await
            .unwrap();
        let events = store
            .list_recording_events(owner(), recording, 0, 100)
            .await
            .unwrap();
        let local_events: Vec<_> = events
            .iter()
            .filter(|event| {
                event.event_type == "transcript"
                    && event.payload["stream_id"] == 0
                    && event.payload["channel_index"] == 0
            })
            .collect();
        assert_eq!(local_events.len(), 1, "only the post-echo event is emitted");
        let utterances = local_events[0].payload["transcript"]["utterances"]
            .as_array()
            .unwrap();
        assert_eq!(utterances.len(), 1);
        assert_eq!(utterances[0]["text"], "own words");
        assert!(utterances[0].get("echo").is_none());
        let ready: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM webhook_events WHERE event_type = 'transcript.ready' \
             AND data->>'job_id' = $1 AND data->>'transcript_id' = $2",
        )
        .bind(local_job.to_string())
        .bind(transcript_id.0.to_string())
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(
            ready, 1,
            "transcript.ready is emitted once after echo apply"
        );
        assert!(
            events
                .iter()
                .any(|event| event.event_type == "status" && event.payload["status"] == "ready")
        );
        assert!(
            store
                .get_session_track_final_transcript(owner(), session, local)
                .await
                .unwrap()
                .unwrap()
                .1
                .utterances[1]
                .echo
                .is_some()
        );
    }

    async fn relationship_session(
        store: &Store,
    ) -> (
        SessionId,
        RecordingId,
        sap_domain::TrackRef,
        sap_domain::TrackRef,
    ) {
        let local = sap_domain::TrackRef {
            stream_id: 0,
            channel_index: 0,
        };
        let remote = sap_domain::TrackRef {
            stream_id: 0,
            channel_index: 1,
        };
        let session = store
            .create_session_with_relationships(
                owner(),
                "local",
                DraftMode::Server,
                "audio/wav",
                serde_json::json!({}),
                &[sap_domain::TrackRelationship { local, remote }],
            )
            .await
            .unwrap();
        let recording = store
            .create_recording(
                owner(),
                session,
                RecordingSource::Upload,
                None,
                Some(8),
                None,
            )
            .await
            .unwrap();
        for (stream, channel) in [(0, 0), (0, 1)] {
            store
                .add_session_chunk(owner(), session, stream, channel, 0, "chunk", 4)
                .await
                .unwrap();
        }
        store.close_session(owner(), session).await.unwrap();
        (session, recording, local, remote)
    }

    async fn local_events_and_ready(
        store: &Store,
        recording: RecordingId,
        session: SessionId,
        local_job: Uuid,
    ) -> (usize, usize) {
        let events = store
            .list_recording_events(owner(), recording, 0, 100)
            .await
            .unwrap();
        let local_events = events
            .iter()
            .filter(|event| {
                event.event_type == "transcript"
                    && event.payload["stream_id"] == 0
                    && event.payload["channel_index"] == 0
            })
            .count();
        let ready: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM webhook_events WHERE event_type = 'transcript.ready' \
             AND data->>'job_id' = $1",
        )
        .bind(local_job.to_string())
        .fetch_one(store.pool())
        .await
        .unwrap();
        let _ = session;
        (local_events, usize::try_from(ready).unwrap())
    }

    #[tokio::test]
    async fn remote_transcription_terminal_failure_flushes_deferred_local_transcript() {
        let (_guard, store, _db_lock) = store().await;
        let (session, recording, _local, remote) = relationship_session(&store).await;
        let local_transcript = voiced_transcript(vec![
            utterance("own words", 0, 300),
            utterance("more words", 350, 800),
        ]);
        assemble_and_transcribe_track(&store, (0, 0), &local_transcript).await;
        let local_job: Uuid = sqlx::query_scalar(
            "SELECT job_id FROM session_jobs WHERE session_id = $1 AND stream_id = 0 \
             AND channel_index = 0",
        )
        .bind(session.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        let (events, ready) = local_events_and_ready(&store, recording, session, local_job).await;
        assert_eq!((events, ready), (0, 0));
        let assembly = store
            .claim(
                "worker",
                &[WorkKind::AssembleSession],
                Duration::from_secs(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                u16::try_from(assembly.input["stream_id"].as_u64().unwrap()).unwrap(),
                u16::try_from(assembly.input["channel_index"].as_u64().unwrap()).unwrap(),
            ),
            (remote.stream_id, remote.channel_index)
        );
        store
            .complete_assembly(
                &assembly,
                &AudioObject {
                    id: AudioObjectId::new(),
                    destination: "local".into(),
                    object_key: format!("{}.wav", Uuid::new_v4()),
                    media_type: "audio/wav".into(),
                    size_bytes: 5,
                },
            )
            .await
            .unwrap();
        for attempt in 1..=3 {
            let claim = store
                .claim("worker", &[WorkKind::Transcribe], Duration::from_secs(30))
                .await
                .unwrap()
                .unwrap();
            let outcome = store
                .fail(&claim, "remote ASR failed", Duration::ZERO)
                .await
                .unwrap();
            if attempt < 3 {
                assert_eq!(outcome, FailureOutcome::RetryScheduled);
                let (events, ready) =
                    local_events_and_ready(&store, recording, session, local_job).await;
                assert_eq!((events, ready), (0, 0));
            } else {
                assert_eq!(outcome, FailureOutcome::Failed);
            }
        }
        let (events, ready) = local_events_and_ready(&store, recording, session, local_job).await;
        assert_eq!(
            events, 1,
            "deferred local event flushed on remote terminal failure"
        );
        assert_eq!(ready, 1, "deferred transcript.ready flushed exactly once");
        let events = store
            .list_recording_events(owner(), recording, 0, 100)
            .await
            .unwrap();
        let local_event = events
            .iter()
            .find(|event| {
                event.event_type == "transcript"
                    && event.payload["stream_id"] == 0
                    && event.payload["channel_index"] == 0
            })
            .unwrap();
        assert_eq!(
            local_event.payload["transcript"]["utterances"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert!(
            events
                .iter()
                .any(|event| event.event_type == "status" && event.payload["status"] == "partial")
        );
        let echo_jobs: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM work_items w JOIN jobs j ON j.id = w.job_id \
             WHERE j.session_id = $1 AND w.kind = 'track_echo'",
        )
        .bind(session.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(echo_jobs, 0);
    }

    #[tokio::test]
    async fn track_echo_terminal_failure_flushes_deferred_local_transcript_once() {
        let (_guard, store, _db_lock) = store().await;
        let (session, recording, local, _remote) = relationship_session(&store).await;
        let local_transcript = voiced_transcript(vec![
            utterance("own words", 0, 300),
            utterance("echo words", 600, 1600),
        ]);
        assemble_and_transcribe_track(&store, (0, 0), &local_transcript).await;
        assemble_and_transcribe_track(&store, (0, 1), &final_transcript("remote")).await;
        let local_job: Uuid = sqlx::query_scalar(
            "SELECT job_id FROM session_jobs WHERE session_id = $1 AND stream_id = 0 \
             AND channel_index = 0",
        )
        .bind(session.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        let (events, ready) = local_events_and_ready(&store, recording, session, local_job).await;
        assert_eq!((events, ready), (0, 0));
        let (transcript_id, mut transcript) = store
            .get_session_track_final_transcript(owner(), session, local)
            .await
            .unwrap()
            .unwrap();
        transcript.utterances[1].echo = Some(sap_domain::EchoInfo {
            reason: "matches delayed remote track audio and text".into(),
            delay_ms: 100,
            level_db: -12.0,
            residual_ratio: 0.05,
            text_similarity: 0.95,
        });
        sqlx::query("UPDATE transcripts SET content = $2 WHERE id = $1")
            .bind(transcript_id.0)
            .bind(serde_json::to_value(&transcript).unwrap())
            .execute(store.pool())
            .await
            .unwrap();
        let claim = store
            .claim("worker", &[WorkKind::TrackEcho], Duration::from_secs(30))
            .await
            .unwrap()
            .unwrap();
        let first = store
            .fail(&claim, "echo attempt 1", Duration::ZERO)
            .await
            .unwrap();
        assert_eq!(first, FailureOutcome::RetryScheduled);
        let claim = store
            .claim("worker", &[WorkKind::TrackEcho], Duration::from_secs(30))
            .await
            .unwrap()
            .unwrap();
        let second = store
            .fail(&claim, "echo attempt 2", Duration::ZERO)
            .await
            .unwrap();
        assert_eq!(second, FailureOutcome::RetryScheduled);
        let (events, ready) = local_events_and_ready(&store, recording, session, local_job).await;
        assert_eq!((events, ready), (0, 0));
        let claim = store
            .claim("worker", &[WorkKind::TrackEcho], Duration::from_secs(30))
            .await
            .unwrap()
            .unwrap();
        let third = store
            .fail(&claim, "echo attempt 3", Duration::ZERO)
            .await
            .unwrap();
        assert_eq!(third, FailureOutcome::Failed);
        let (events, ready) = local_events_and_ready(&store, recording, session, local_job).await;
        assert_eq!(events, 1);
        assert_eq!(ready, 1);
        let events = store
            .list_recording_events(owner(), recording, 0, 100)
            .await
            .unwrap();
        let local_event = events
            .iter()
            .find(|event| {
                event.event_type == "transcript"
                    && event.payload["stream_id"] == 0
                    && event.payload["channel_index"] == 0
            })
            .unwrap();
        let utterances = local_event.payload["transcript"]["utterances"]
            .as_array()
            .unwrap();
        assert_eq!(utterances.len(), 1);
        assert_eq!(utterances[0]["text"], "own words");
        let echo_status: String = sqlx::query_scalar(
            "SELECT j.status FROM jobs j JOIN work_items w ON w.job_id = j.id \
             WHERE j.session_id = $1 AND w.kind = 'track_echo'",
        )
        .bind(session.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(echo_status, "failed");
        assert!(
            events
                .iter()
                .any(|event| event.event_type == "status" && event.payload["status"] == "ready")
        );
    }

    #[tokio::test]
    async fn local_transcript_is_not_deferred_when_remote_already_failed() {
        let (_guard, store, _db_lock) = store().await;
        let (session, recording, _local, remote) = relationship_session(&store).await;
        let remote_job: Uuid = sqlx::query_scalar(
            "SELECT job_id FROM session_jobs WHERE session_id = $1 AND stream_id = $2 \
             AND channel_index = $3",
        )
        .bind(session.0)
        .bind(i32::from(remote.stream_id))
        .bind(i32::from(remote.channel_index))
        .fetch_one(store.pool())
        .await
        .unwrap();
        sqlx::query("UPDATE jobs SET status = 'failed' WHERE id = $1")
            .bind(remote_job)
            .execute(store.pool())
            .await
            .unwrap();
        sqlx::query("UPDATE work_items SET status = 'failed' WHERE job_id = $1")
            .bind(remote_job)
            .execute(store.pool())
            .await
            .unwrap();
        assemble_and_transcribe_track(
            &store,
            (0, 0),
            &voiced_transcript(vec![utterance("own words", 0, 300)]),
        )
        .await;
        let local_job: Uuid = sqlx::query_scalar(
            "SELECT job_id FROM session_jobs WHERE session_id = $1 AND stream_id = 0 \
             AND channel_index = 0",
        )
        .bind(session.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        let (events, ready) = local_events_and_ready(&store, recording, session, local_job).await;
        assert_eq!((events, ready), (1, 1));
    }

    #[tokio::test]
    async fn remote_failure_flush_waits_for_local_completion_session_lock() {
        let (_guard, store, _db_lock) = store().await;
        let (session, recording, local, remote) = relationship_session(&store).await;
        for _ in 0..2 {
            let assembly = store
                .claim(
                    "worker",
                    &[WorkKind::AssembleSession],
                    Duration::from_secs(30),
                )
                .await
                .unwrap()
                .unwrap();
            store
                .complete_assembly(
                    &assembly,
                    &AudioObject {
                        id: AudioObjectId::new(),
                        destination: "local".into(),
                        object_key: format!("{}.wav", Uuid::new_v4()),
                        media_type: "audio/wav".into(),
                        size_bytes: 5,
                    },
                )
                .await
                .unwrap();
        }
        let remote_job: Uuid = sqlx::query_scalar(
            "SELECT job_id FROM session_jobs WHERE session_id = $1 AND stream_id = $2 \
             AND channel_index = $3",
        )
        .bind(session.0)
        .bind(i32::from(remote.stream_id))
        .bind(i32::from(remote.channel_index))
        .fetch_one(store.pool())
        .await
        .unwrap();
        sqlx::query(
            "UPDATE work_items SET max_attempts = 1 \
             WHERE job_id = $1 AND kind = 'transcribe'",
        )
        .bind(remote_job)
        .execute(store.pool())
        .await
        .unwrap();
        let first = store
            .claim("worker", &[WorkKind::Transcribe], Duration::from_secs(30))
            .await
            .unwrap()
            .unwrap();
        let second = store
            .claim("worker", &[WorkKind::Transcribe], Duration::from_secs(30))
            .await
            .unwrap()
            .unwrap();
        let claim_track = |claim: &Claim| {
            (
                u16::try_from(claim.input["stream_id"].as_u64().unwrap()).unwrap(),
                u16::try_from(claim.input["channel_index"].as_u64().unwrap()).unwrap(),
            )
        };
        let (local_claim, remote_claim) =
            if claim_track(&first) == (local.stream_id, local.channel_index) {
                (first, second)
            } else {
                (second, first)
            };
        assert_eq!(
            claim_track(&remote_claim),
            (remote.stream_id, remote.channel_index)
        );

        let mut local_transcript = voiced_transcript(vec![
            utterance("own words", 0, 300),
            utterance("echo words", 600, 1600),
        ]);
        local_transcript.utterances[1].echo = Some(sap_domain::EchoInfo {
            reason: "matches delayed remote track audio and text".into(),
            delay_ms: 100,
            level_db: -12.0,
            residual_ratio: 0.05,
            text_similarity: 0.95,
        });
        let content = serde_json::to_value(&local_transcript).unwrap();
        let transcript_id = Uuid::new_v4();
        let mut tx = store.pool().begin().await.unwrap();
        sqlx::query("SELECT id FROM sessions WHERE id = $1 FOR UPDATE")
            .bind(session.0)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("UPDATE work_items SET status = 'succeeded', lease_owner = NULL WHERE id = $1")
            .bind(local_claim.work_id.0)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO transcripts \
             (id, job_id, session_id, status, content, stream_id, channel_index, \
              tenant_id, app_id) \
             VALUES ($1, $2, $3, 'final', $4, $5, $6, $7, $8)",
        )
        .bind(transcript_id)
        .bind(local_claim.job_id.0)
        .bind(session.0)
        .bind(&content)
        .bind(i32::from(local.stream_id))
        .bind(i32::from(local.channel_index))
        .bind(owner().tenant_id.0)
        .bind(owner().app_id.0)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query("UPDATE jobs SET status = 'succeeded' WHERE id = $1")
            .bind(local_claim.job_id.0)
            .execute(&mut *tx)
            .await
            .unwrap();

        let fail_store = store.clone();
        let fail_claim = remote_claim.clone();
        let handle = tokio::spawn(async move {
            fail_store
                .fail(&fail_claim, "remote ASR failed", Duration::ZERO)
                .await
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !handle.is_finished(),
            "remote failure flush must wait for the session lock held by local completion"
        );
        tx.commit().await.unwrap();
        let outcome = handle.await.unwrap().unwrap();
        assert_eq!(outcome, FailureOutcome::Failed);
        let (events, ready) =
            local_events_and_ready(&store, recording, session, local_claim.job_id.0).await;
        assert_eq!((events, ready), (1, 1));
        let events = store
            .list_recording_events(owner(), recording, 0, 100)
            .await
            .unwrap();
        let local_event = events
            .iter()
            .find(|event| {
                event.event_type == "transcript"
                    && event.payload["stream_id"] == 0
                    && event.payload["channel_index"] == 0
            })
            .unwrap();
        let utterances = local_event.payload["transcript"]["utterances"]
            .as_array()
            .unwrap();
        assert_eq!(utterances.len(), 1);
        assert_eq!(utterances[0]["text"], "own words");
        let echo_jobs: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM work_items w JOIN jobs j ON j.id = w.job_id \
             WHERE j.session_id = $1 AND w.kind = 'track_echo'",
        )
        .bind(session.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(echo_jobs, 0);
    }
}
