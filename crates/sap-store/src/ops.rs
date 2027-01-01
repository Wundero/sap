//! Administrative operations reads and model evaluation/shadow result persistence.

use sap_domain::{AppId, JobId, SessionId, TenantId};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::{Store, StoreError};

/// Filters for listing jobs without tenant content.
#[derive(Debug, Clone, Default)]
pub struct AdminJobFilter {
    /// Restrict to a tenant.
    pub tenant_id: Option<TenantId>,
    /// Restrict to an app.
    pub app_id: Option<AppId>,
    /// Restrict to a session.
    pub session_id: Option<SessionId>,
    /// Restrict to a job status.
    pub status: Option<String>,
    /// Restrict to a queue.
    pub queue: Option<String>,
    /// Restrict to jobs with a model audit record for this model id.
    pub model_id: Option<String>,
    /// Return jobs with id lower than this cursor.
    pub cursor: Option<JobId>,
    /// Maximum rows to return.
    pub limit: i64,
}

/// One job without its policy, result, user reference, or raw error text.
#[derive(Debug, Clone)]
pub struct AdminJobRecord {
    /// Job identifier.
    pub id: JobId,
    /// Owning tenant.
    pub tenant_id: TenantId,
    /// Owning app.
    pub app_id: AppId,
    /// Linked session, when any.
    pub session_id: Option<SessionId>,
    /// Audio object processed by this job, when any.
    pub audio_id: Option<Uuid>,
    /// Job lifecycle status.
    pub status: String,
    /// Queue class.
    pub queue: String,
    /// Queue priority.
    pub priority: i16,
    /// Safe error code derived from status and prior attempts; never raw error text.
    pub error_code: Option<String>,
    /// Creation timestamp.
    pub created_at: String,
    /// Last update timestamp.
    pub updated_at: String,
}

/// One model recorded for a job's model audit.
#[derive(Debug, Clone)]
pub struct AdminJobModelRecord {
    /// Model identifier.
    pub model_id: String,
    /// Model version.
    pub model_version: String,
    /// Weights checksum.
    pub checksum: String,
    /// Pipeline stage or purpose.
    pub purpose: String,
}

/// Counts for one work queue.
#[derive(Debug, Clone)]
pub struct AdminWorkQueueRecord {
    /// Queue name.
    pub queue: String,
    /// Pending work items.
    pub pending: i64,
    /// Currently leased work items.
    pub leased: i64,
    /// Succeeded work items.
    pub succeeded: i64,
    /// Failed work items.
    pub failed: i64,
    /// Oldest pending availability timestamp, when pending work exists.
    pub oldest_pending_at: Option<String>,
}

/// One worker identity currently holding work leases.
#[derive(Debug, Clone)]
pub struct AdminWorkerRecord {
    /// Worker identifier recorded on leases.
    pub worker_id: String,
    /// Number of active leases.
    pub active_leases: i64,
    /// Queues covered by active leases.
    pub queues: Vec<String>,
    /// Work kinds covered by active leases.
    pub kinds: Vec<String>,
    /// Earliest expiry among active leases.
    pub oldest_lease_expires_at: Option<String>,
}

/// One recorded model evaluation gate result.
#[derive(Debug, Clone)]
pub struct AdminModelEvaluationRecord {
    /// Row identifier.
    pub id: Uuid,
    /// Model identifier.
    pub model_id: String,
    /// Model version.
    pub model_version: String,
    /// Weights checksum.
    pub checksum: String,
    /// Golden set version.
    pub golden_version: String,
    /// Golden manifest content commit.
    pub golden_commit: String,
    /// Evaluated split.
    pub split: String,
    /// Candidate system label.
    pub candidate_system: String,
    /// Current system label.
    pub current_system: String,
    /// Whether the candidate passed the gate.
    pub passed: bool,
    /// Missing or failed items.
    pub missing_items: i32,
    /// Count of failed metric slots.
    pub failed_metrics: i32,
    /// Metric results, stored as a sanitized JSON array.
    pub metrics: Value,
    /// Creation timestamp.
    pub created_at: String,
}

/// A new model evaluation gate result.
#[derive(Debug, Clone)]
pub struct NewAdminModelEvaluation {
    /// Model identifier.
    pub model_id: String,
    /// Model version.
    pub model_version: String,
    /// Weights checksum.
    pub checksum: String,
    /// Golden set version.
    pub golden_version: String,
    /// Golden manifest content commit.
    pub golden_commit: String,
    /// Evaluated split.
    pub split: String,
    /// Candidate system label.
    pub candidate_system: String,
    /// Current system label.
    pub current_system: String,
    /// Whether the candidate passed the gate.
    pub passed: bool,
    /// Missing or failed items.
    pub missing_items: i32,
    /// Count of failed metric slots.
    pub failed_metrics: i32,
    /// Sanitized metric array.
    pub metrics: Value,
}

/// Filters for listing model evaluation results.
#[derive(Debug, Clone, Default)]
pub struct AdminModelEvaluationFilter {
    /// Restrict to a model id.
    pub model_id: Option<String>,
    /// Restrict to a model version.
    pub model_version: Option<String>,
    /// Only rows at or after this timestamp.
    pub after: Option<String>,
    /// Only rows at or before this timestamp.
    pub before: Option<String>,
    /// Return rows with id lower than this cursor.
    pub cursor: Option<Uuid>,
    /// Maximum rows to return.
    pub limit: i64,
}

/// One recorded shadow evaluation summary.
#[derive(Debug, Clone)]
pub struct AdminModelShadowRecord {
    /// Row identifier.
    pub id: Uuid,
    /// Model identifier.
    pub model_id: String,
    /// Model version.
    pub model_version: String,
    /// Weights checksum.
    pub checksum: String,
    /// Session that triggered the shadow run, when any.
    pub session_id: Option<SessionId>,
    /// Job that triggered the shadow run, when any.
    pub job_id: Option<JobId>,
    /// `succeeded` or `failed`.
    pub outcome: String,
    /// Safe error code; never raw error text.
    pub error_code: Option<String>,
    /// Runtime in milliseconds.
    pub latency_ms: i64,
    /// Number of utterances produced on success.
    pub utterances: Option<i32>,
    /// Creation timestamp.
    pub created_at: String,
}

/// A new shadow evaluation summary.
#[derive(Debug, Clone)]
pub struct NewAdminShadowResult {
    /// Model identifier.
    pub model_id: String,
    /// Model version.
    pub model_version: String,
    /// Weights checksum.
    pub checksum: String,
    /// Session that triggered the shadow run, when any.
    pub session_id: Option<SessionId>,
    /// Job that triggered the shadow run, when any.
    pub job_id: Option<JobId>,
    /// `succeeded` or `failed`.
    pub outcome: String,
    /// Safe error code; never raw error text.
    pub error_code: Option<String>,
    /// Runtime in milliseconds.
    pub latency_ms: i64,
    /// Number of utterances produced on success.
    pub utterances: Option<i32>,
}

/// Filters for listing model shadow results.
#[derive(Debug, Clone, Default)]
pub struct AdminModelShadowFilter {
    /// Restrict to a model id.
    pub model_id: Option<String>,
    /// Restrict to a model version.
    pub model_version: Option<String>,
    /// Restrict to a session.
    pub session_id: Option<SessionId>,
    /// Restrict to a job.
    pub job_id: Option<JobId>,
    /// Restrict to an outcome.
    pub outcome: Option<String>,
    /// Only rows at or after this timestamp.
    pub after: Option<String>,
    /// Only rows at or before this timestamp.
    pub before: Option<String>,
    /// Return rows with id lower than this cursor.
    pub cursor: Option<Uuid>,
    /// Maximum rows to return.
    pub limit: i64,
}

fn job_from_row(row: &sqlx::postgres::PgRow) -> Result<AdminJobRecord, StoreError> {
    Ok(AdminJobRecord {
        id: JobId(row.try_get("id")?),
        tenant_id: TenantId(row.try_get("tenant_id")?),
        app_id: AppId(row.try_get("app_id")?),
        session_id: row.try_get::<Option<Uuid>, _>("session_id")?.map(SessionId),
        audio_id: row.try_get("audio_id")?,
        status: row.try_get("status")?,
        queue: row.try_get("queue")?,
        priority: row.try_get("priority")?,
        error_code: row.try_get("error_code")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn evaluation_from_row(
    row: &sqlx::postgres::PgRow,
) -> Result<AdminModelEvaluationRecord, StoreError> {
    Ok(AdminModelEvaluationRecord {
        id: row.try_get("id")?,
        model_id: row.try_get("model_id")?,
        model_version: row.try_get("model_version")?,
        checksum: row.try_get("checksum")?,
        golden_version: row.try_get("golden_version")?,
        golden_commit: row.try_get("golden_commit")?,
        split: row.try_get("split")?,
        candidate_system: row.try_get("candidate_system")?,
        current_system: row.try_get("current_system")?,
        passed: row.try_get("passed")?,
        missing_items: row.try_get("missing_items")?,
        failed_metrics: row.try_get("failed_metrics")?,
        metrics: row.try_get("metrics")?,
        created_at: row.try_get("created_at")?,
    })
}

fn shadow_from_row(row: &sqlx::postgres::PgRow) -> Result<AdminModelShadowRecord, StoreError> {
    Ok(AdminModelShadowRecord {
        id: row.try_get("id")?,
        model_id: row.try_get("model_id")?,
        model_version: row.try_get("model_version")?,
        checksum: row.try_get("checksum")?,
        session_id: row.try_get::<Option<Uuid>, _>("session_id")?.map(SessionId),
        job_id: row.try_get::<Option<Uuid>, _>("job_id")?.map(JobId),
        outcome: row.try_get("outcome")?,
        error_code: row.try_get("error_code")?,
        latency_ms: row.try_get("latency_ms")?,
        utterances: row.try_get("utterances")?,
        created_at: row.try_get("created_at")?,
    })
}

impl Store {
    /// Lists jobs matching the admin filter, newest first.
    pub async fn list_admin_jobs(
        &self,
        filter: &AdminJobFilter,
    ) -> Result<Vec<AdminJobRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT j.id, j.tenant_id, j.app_id, j.session_id, j.audio_id, \
        j.status, j.queue, j.priority, \
        CASE WHEN j.status = 'failed' THEN 'job_failed' \
             WHEN EXISTS (SELECT 1 FROM work_items w WHERE w.job_id = j.id \
                          AND w.last_error IS NOT NULL) THEN 'attempt_failed' \
             ELSE NULL END AS error_code, \
        to_char(j.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at, \
        to_char(j.updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS updated_at \
 FROM jobs j \
             WHERE ($1::uuid IS NULL OR j.tenant_id = $1) \
               AND ($2::uuid IS NULL OR j.app_id = $2) \
               AND ($3::uuid IS NULL OR j.session_id = $3) \
               AND ($4::text IS NULL OR j.status = $4) \
               AND ($5::text IS NULL OR j.queue = $5) \
               AND ($6::text IS NULL OR EXISTS (SELECT 1 FROM model_audit_records m \
                    WHERE m.job_id = j.id AND m.model_id = $6)) \
               AND ($7::uuid IS NULL OR j.id < $7) \
             ORDER BY j.id DESC LIMIT $8",
        )
            .bind(filter.tenant_id.map(|id| id.0))
            .bind(filter.app_id.map(|id| id.0))
            .bind(filter.session_id.map(|id| id.0))
            .bind(filter.status.as_deref())
            .bind(filter.queue.as_deref())
            .bind(filter.model_id.as_deref())
            .bind(filter.cursor.map(|id| id.0))
            .bind(filter.limit.clamp(1, 500) + 1)
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(job_from_row).collect()
    }

    /// Returns one job without tenant content or raw error text.
    pub async fn get_admin_job(&self, id: JobId) -> Result<Option<AdminJobRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT j.id, j.tenant_id, j.app_id, j.session_id, j.audio_id, \
        j.status, j.queue, j.priority, \
        CASE WHEN j.status = 'failed' THEN 'job_failed' \
             WHEN EXISTS (SELECT 1 FROM work_items w WHERE w.job_id = j.id \
                          AND w.last_error IS NOT NULL) THEN 'attempt_failed' \
             ELSE NULL END AS error_code, \
        to_char(j.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at, \
        to_char(j.updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS updated_at \
 FROM jobs j WHERE j.id = $1",
        )
        .bind(id.0)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(job_from_row).transpose()
    }

    /// Lists distinct models recorded in model audit for one job.
    pub async fn list_admin_job_models(
        &self,
        id: JobId,
    ) -> Result<Vec<AdminJobModelRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT DISTINCT model_id, model_version, model_checksum, purpose \
             FROM model_audit_records WHERE job_id = $1 \
             ORDER BY model_id, model_version, purpose",
        )
        .bind(id.0)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(AdminJobModelRecord {
                    model_id: row.try_get("model_id")?,
                    model_version: row.try_get("model_version")?,
                    checksum: row.try_get("model_checksum")?,
                    purpose: row.try_get("purpose")?,
                })
            })
            .collect()
    }

    /// Summarizes work items by queue and status.
    pub async fn list_admin_work_queues(
        &self,
        tenant_id: Option<TenantId>,
        app_id: Option<AppId>,
    ) -> Result<Vec<AdminWorkQueueRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT queue, \
                    count(*) FILTER (WHERE status = 'pending')::bigint AS pending, \
                    count(*) FILTER (WHERE status = 'leased')::bigint AS leased, \
                    count(*) FILTER (WHERE status = 'succeeded')::bigint AS succeeded, \
                    count(*) FILTER (WHERE status = 'failed')::bigint AS failed, \
                    to_char(min(available_at) FILTER (WHERE status = 'pending') \
                        AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS oldest_pending_at \
             FROM work_items \
             WHERE ($1::uuid IS NULL OR tenant_id = $1) \
               AND ($2::uuid IS NULL OR app_id = $2) \
             GROUP BY queue ORDER BY queue",
        )
        .bind(tenant_id.map(|id| id.0))
        .bind(app_id.map(|id| id.0))
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(AdminWorkQueueRecord {
                    queue: row.try_get("queue")?,
                    pending: row.try_get("pending")?,
                    leased: row.try_get("leased")?,
                    succeeded: row.try_get("succeeded")?,
                    failed: row.try_get("failed")?,
                    oldest_pending_at: row.try_get("oldest_pending_at")?,
                })
            })
            .collect()
    }

    /// Lists worker identities with active work leases.
    pub async fn list_admin_workers(
        &self,
        tenant_id: Option<TenantId>,
        app_id: Option<AppId>,
    ) -> Result<Vec<AdminWorkerRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT lease_owner, count(*)::bigint AS active_leases, \
                    array_agg(DISTINCT queue ORDER BY queue) AS queues, \
                    array_agg(DISTINCT kind ORDER BY kind) AS kinds, \
                    to_char(min(lease_expires_at) AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS oldest_lease_expires_at \
             FROM work_items \
             WHERE status = 'leased' AND lease_owner IS NOT NULL \
               AND ($1::uuid IS NULL OR tenant_id = $1) \
               AND ($2::uuid IS NULL OR app_id = $2) \
             GROUP BY lease_owner ORDER BY lease_owner",
        )
        .bind(tenant_id.map(|id| id.0))
        .bind(app_id.map(|id| id.0))
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(AdminWorkerRecord {
                    worker_id: row.try_get("lease_owner")?,
                    active_leases: row.try_get("active_leases")?,
                    queues: row.try_get("queues")?,
                    kinds: row.try_get("kinds")?,
                    oldest_lease_expires_at: row.try_get("oldest_lease_expires_at")?,
                })
            })
            .collect()
    }

    /// Records an immutable model evaluation gate result.
    pub async fn record_admin_model_evaluation(
        &self,
        evaluation: &NewAdminModelEvaluation,
    ) -> Result<Uuid, StoreError> {
        let id = Uuid::now_v7();
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO model_evaluations \
                (id, model_id, model_version, checksum, golden_version, golden_commit, \
                 split, candidate_system, current_system, passed, missing_items, \
                 failed_metrics, metrics) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
        )
        .bind(id)
        .bind(&evaluation.model_id)
        .bind(&evaluation.model_version)
        .bind(&evaluation.checksum)
        .bind(&evaluation.golden_version)
        .bind(&evaluation.golden_commit)
        .bind(&evaluation.split)
        .bind(&evaluation.candidate_system)
        .bind(&evaluation.current_system)
        .bind(evaluation.passed)
        .bind(evaluation.missing_items)
        .bind(evaluation.failed_metrics)
        .bind(&evaluation.metrics)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO model_evaluation_gates \
                (model_id, version, checksum, golden_commit, passed, summary) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(&evaluation.model_id)
        .bind(&evaluation.model_version)
        .bind(evaluation.checksum.to_ascii_lowercase())
        .bind(&evaluation.golden_commit)
        .bind(evaluation.passed)
        .bind(&evaluation.metrics)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Lists model evaluation results matching the admin filter, newest first.
    pub async fn list_admin_model_evaluations(
        &self,
        filter: &AdminModelEvaluationFilter,
    ) -> Result<Vec<AdminModelEvaluationRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, model_id, model_version, checksum, golden_version, golden_commit, \
                    split, candidate_system, current_system, passed, missing_items, \
                    failed_metrics, metrics, \
                    to_char(created_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at \
             FROM model_evaluations \
             WHERE ($1::text IS NULL OR model_id = $1) \
               AND ($2::text IS NULL OR model_version = $2) \
               AND ($3::text IS NULL OR created_at >= $3::text::timestamptz) \
               AND ($4::text IS NULL OR created_at <= $4::text::timestamptz) \
               AND ($5::uuid IS NULL OR id < $5) \
             ORDER BY id DESC LIMIT $6",
        )
        .bind(filter.model_id.as_deref())
        .bind(filter.model_version.as_deref())
        .bind(filter.after.as_deref())
        .bind(filter.before.as_deref())
        .bind(filter.cursor)
        .bind(filter.limit.clamp(1, 500) + 1)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(evaluation_from_row).collect()
    }

    /// Returns the latest evaluation result for one exact model version and checksum.
    pub async fn latest_admin_model_evaluation(
        &self,
        model_id: &str,
        model_version: &str,
        checksum: &str,
    ) -> Result<Option<AdminModelEvaluationRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT id, model_id, model_version, checksum, golden_version, golden_commit, \
                    split, candidate_system, current_system, passed, missing_items, \
                    failed_metrics, metrics, \
                    to_char(created_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at \
             FROM model_evaluations \
             WHERE model_id = $1 AND model_version = $2 AND checksum = $3 \
             ORDER BY created_at DESC, id DESC LIMIT 1",
        )
        .bind(model_id)
        .bind(model_version)
        .bind(checksum)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(evaluation_from_row).transpose()
    }

    /// Records one shadow evaluation summary without transcript content.
    pub async fn record_admin_model_shadow(
        &self,
        result: &NewAdminShadowResult,
    ) -> Result<Uuid, StoreError> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO model_shadow_results \
                (id, model_id, model_version, checksum, session_id, job_id, outcome, \
                 error_code, latency_ms, utterances) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(id)
        .bind(&result.model_id)
        .bind(&result.model_version)
        .bind(&result.checksum)
        .bind(result.session_id.map(|id| id.0))
        .bind(result.job_id.map(|id| id.0))
        .bind(&result.outcome)
        .bind(&result.error_code)
        .bind(result.latency_ms)
        .bind(result.utterances)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// Lists shadow evaluation results matching the admin filter, newest first.
    pub async fn list_admin_model_shadows(
        &self,
        filter: &AdminModelShadowFilter,
    ) -> Result<Vec<AdminModelShadowRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, model_id, model_version, checksum, session_id, job_id, outcome, \
                    error_code, latency_ms, utterances, \
                    to_char(created_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at \
             FROM model_shadow_results \
             WHERE ($1::text IS NULL OR model_id = $1) \
               AND ($2::text IS NULL OR model_version = $2) \
               AND ($3::uuid IS NULL OR session_id = $3) \
               AND ($4::uuid IS NULL OR job_id = $4) \
               AND ($5::text IS NULL OR outcome = $5) \
               AND ($6::text IS NULL OR created_at >= $6::text::timestamptz) \
               AND ($7::text IS NULL OR created_at <= $7::text::timestamptz) \
               AND ($8::uuid IS NULL OR id < $8) \
             ORDER BY id DESC LIMIT $9",
        )
        .bind(filter.model_id.as_deref())
        .bind(filter.model_version.as_deref())
        .bind(filter.session_id.map(|id| id.0))
        .bind(filter.job_id.map(|id| id.0))
        .bind(filter.outcome.as_deref())
        .bind(filter.after.as_deref())
        .bind(filter.before.as_deref())
        .bind(filter.cursor)
        .bind(filter.limit.clamp(1, 500) + 1)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(shadow_from_row).collect()
    }
}
