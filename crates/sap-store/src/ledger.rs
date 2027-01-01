//! Append-only durable usage ledger, attribution, rollups, and retention.

use std::time::Duration;

use sap_domain::{
    AppId, NetworkClass, NetworkDirection, ObjectRequestKind, OverheadCause, ResourceOwner,
    TenantId, UsageBilling, UsageEntryKind, UsageQuality,
};
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use crate::{Store, StoreError};

/// Reserved tenant id for deployment-wide shared overhead records that are never
/// tenant-billable and never appear under a real tenant.
pub const SHARED_OVERHEAD_TENANT_ID: TenantId = TenantId(Uuid::nil());

const RESOURCE_KINDS: &[&str] = &[
    "recording",
    "session",
    "conversation",
    "speech_request",
    "speaker",
    "job",
    "system",
];

/// One usage record to append.
#[derive(Debug, Clone)]
pub struct NewUsageRecord {
    /// Stable per-operation idempotency key, unique together with `dimension`.
    pub idempotency_key: String,
    /// Original usage or append-only correction.
    pub entry_kind: UsageEntryKind,
    /// Original record being corrected, for corrections.
    pub corrects_id: Option<i64>,
    /// Why a correction was appended.
    pub correction_reason: Option<String>,
    /// Optional RFC 3339 occurrence timestamp; defaults to now.
    pub occurred_at: Option<String>,
    /// Owning tenant.
    pub tenant_id: TenantId,
    /// Owning app, when applicable.
    pub app_id: Option<AppId>,
    /// App-local user reference; resolved to `app_user_id` before storage.
    pub user_ref: Option<String>,
    /// Stable internal sap user id; takes precedence over `user_ref`.
    pub app_user_id: Option<Uuid>,
    /// Optional OAuth client attribution seam for a later slice.
    pub oauth_client_id: Option<Uuid>,
    /// Resource kind.
    pub resource_kind: Option<String>,
    /// Resource identifier.
    pub resource_id: Option<Uuid>,
    /// Recording attribution, retained after deletion.
    pub recording_id: Option<Uuid>,
    /// Session attribution.
    pub session_id: Option<Uuid>,
    /// Conversation attribution.
    pub conversation_id: Option<Uuid>,
    /// Job attribution.
    pub job_id: Option<Uuid>,
    /// Stage inside the operation.
    pub stage: Option<String>,
    /// Attempt number including this attempt.
    pub attempt: i32,
    /// Metered operation name from the catalog.
    pub operation: String,
    /// Metered resource dimension.
    pub dimension: String,
    /// Quantity; non-negative for usage and signed for corrections.
    pub amount: f64,
    /// Measured or estimated quality.
    pub quality: UsageQuality,
    /// Tenant-billable or deployment overhead.
    pub billing: UsageBilling,
    /// Machine or worker identifier.
    pub machine: Option<String>,
    /// Model identifier.
    pub model: Option<String>,
    /// Model version.
    pub model_version: Option<String>,
    /// Trace correlation identifier.
    pub trace_id: Option<String>,
    /// Low-cardinality error class when applicable.
    pub error_type: Option<String>,
    /// Storage destination name or shared resource kind for costing.
    pub destination: Option<String>,
    /// Network destination class for network and storage-transfer bytes.
    pub network_class: Option<NetworkClass>,
    /// Object-storage request type for storage request records.
    pub request_type: Option<ObjectRequestKind>,
    /// Network direction relative to the server.
    pub direction: Option<NetworkDirection>,
}

impl NewUsageRecord {
    /// Creates a tenant-billable usage record for one operation and dimension.
    #[must_use]
    pub fn new(
        owner: ResourceOwner,
        operation: impl Into<String>,
        dimension: impl Into<String>,
        amount: f64,
        quality: UsageQuality,
    ) -> Self {
        Self {
            idempotency_key: String::new(),
            entry_kind: UsageEntryKind::Usage,
            corrects_id: None,
            correction_reason: None,
            occurred_at: None,
            tenant_id: owner.tenant_id,
            app_id: Some(owner.app_id),
            user_ref: None,
            app_user_id: None,
            oauth_client_id: None,
            resource_kind: None,
            resource_id: None,
            recording_id: None,
            session_id: None,
            conversation_id: None,
            job_id: None,
            stage: None,
            attempt: 0,
            operation: operation.into(),
            dimension: dimension.into(),
            amount,
            quality,
            billing: UsageBilling::Billable,
            machine: None,
            model: None,
            model_version: None,
            trace_id: None,
            error_type: None,
            destination: None,
            network_class: None,
            request_type: None,
            direction: None,
        }
    }

    /// Creates a deployment-wide shared overhead record (never tenant usage).
    #[must_use]
    pub fn shared_overhead(
        operation: impl Into<String>,
        dimension: impl Into<String>,
        amount: f64,
        quality: UsageQuality,
    ) -> Self {
        Self {
            idempotency_key: String::new(),
            entry_kind: UsageEntryKind::Usage,
            corrects_id: None,
            correction_reason: None,
            occurred_at: None,
            tenant_id: SHARED_OVERHEAD_TENANT_ID,
            app_id: None,
            user_ref: None,
            app_user_id: None,
            oauth_client_id: None,
            resource_kind: Some("system".into()),
            resource_id: None,
            recording_id: None,
            session_id: None,
            conversation_id: None,
            job_id: None,
            stage: None,
            attempt: 0,
            operation: operation.into(),
            dimension: dimension.into(),
            amount,
            quality,
            billing: UsageBilling::Overhead(OverheadCause::SharedService),
            machine: None,
            model: None,
            model_version: None,
            trace_id: None,
            error_type: None,
            destination: None,
            network_class: None,
            request_type: None,
            direction: None,
        }
    }

    /// Sets the idempotency key.
    #[must_use]
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = key.into();
        self
    }

    /// Sets the app-local user reference (resolved to an internal id on append).
    #[must_use]
    pub fn user_ref(mut self, user_ref: Option<&str>) -> Self {
        self.user_ref = user_ref.map(str::to_owned);
        self
    }

    /// Sets the internal user id directly.
    #[must_use]
    pub fn app_user_id(mut self, id: Uuid) -> Self {
        self.app_user_id = Some(id);
        self
    }

    /// Sets the OAuth client seam.
    #[must_use]
    pub fn oauth_client(mut self, id: Uuid) -> Self {
        self.oauth_client_id = Some(id);
        self
    }

    /// Sets the resource kind and id explicitly.
    #[must_use]
    pub fn resource(mut self, kind: &str, id: Uuid) -> Self {
        self.resource_kind = Some(kind.to_owned());
        self.resource_id = Some(id);
        self
    }

    /// Sets recording attribution.
    #[must_use]
    pub fn recording(mut self, id: Uuid) -> Self {
        self.recording_id = Some(id);
        self
    }

    /// Sets session attribution.
    #[must_use]
    pub fn session(mut self, id: Uuid) -> Self {
        self.session_id = Some(id);
        self
    }

    /// Sets conversation attribution.
    #[must_use]
    pub fn conversation(mut self, id: Uuid) -> Self {
        self.conversation_id = Some(id);
        self
    }

    /// Sets job attribution.
    #[must_use]
    pub fn job(mut self, id: Uuid) -> Self {
        self.job_id = Some(id);
        self
    }

    /// Sets stage and attempt.
    #[must_use]
    pub fn stage(mut self, stage: impl Into<String>, attempt: i32) -> Self {
        self.stage = Some(stage.into());
        self.attempt = attempt;
        self
    }

    /// Sets model and version.
    #[must_use]
    pub fn model(mut self, model: Option<String>, version: Option<String>) -> Self {
        self.model = model;
        self.model_version = version;
        self
    }

    /// Sets the machine or worker identifier.
    #[must_use]
    pub fn machine(mut self, machine: impl Into<String>) -> Self {
        self.machine = Some(machine.into());
        self
    }

    /// Marks the record as deployment overhead.
    #[must_use]
    pub fn overhead(mut self, cause: OverheadCause) -> Self {
        self.billing = UsageBilling::Overhead(cause);
        self
    }

    /// Marks the record as an append-only correction.
    #[must_use]
    pub fn correction(mut self, corrects_id: Option<i64>, reason: impl Into<String>) -> Self {
        self.entry_kind = UsageEntryKind::Correction;
        self.corrects_id = corrects_id;
        self.correction_reason = Some(reason.into());
        self
    }

    /// Sets an explicit occurrence timestamp (RFC 3339).
    #[must_use]
    pub fn occurred_at(mut self, occurred_at: impl Into<String>) -> Self {
        self.occurred_at = Some(occurred_at.into());
        self
    }

    /// Sets the trace id.
    #[must_use]
    pub fn trace_id(mut self, trace_id: impl Into<String>) -> Self {
        self.trace_id = Some(trace_id.into());
        self
    }

    /// Sets the error class.
    #[must_use]
    pub fn error_type(mut self, error_type: impl Into<String>) -> Self {
        self.error_type = Some(error_type.into());
        self
    }

    /// Sets the storage destination or network destination detail.
    #[must_use]
    pub fn destination(mut self, destination: impl Into<String>) -> Self {
        self.destination = Some(destination.into());
        self
    }

    /// Sets the network destination class.
    #[must_use]
    pub fn network_class(mut self, class: NetworkClass) -> Self {
        self.network_class = Some(class);
        self
    }

    /// Sets the object-storage request type.
    #[must_use]
    pub fn request_type(mut self, request_type: ObjectRequestKind) -> Self {
        self.request_type = Some(request_type);
        self
    }

    /// Sets the network direction.
    #[must_use]
    pub fn direction(mut self, direction: NetworkDirection) -> Self {
        self.direction = Some(direction);
        self
    }

    /// Sets the stage label without an attempt number.
    #[must_use]
    pub fn stage_name(mut self, stage: impl Into<String>) -> Self {
        self.stage = Some(stage.into());
        self
    }
}

/// Result of rebuilding rollups from detail records.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageRollupRebuild {
    /// Hourly rollup rows written.
    pub hourly: u64,
    /// Daily rollup rows written.
    pub daily: u64,
}

/// Resolves an app-local user reference to a stable internal sap user id.
pub async fn resolve_app_user_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    user_ref: &str,
) -> Result<Uuid, StoreError> {
    if user_ref.trim().is_empty() || user_ref.chars().count() > 512 {
        return Err(StoreError::Validation(
            "user reference must contain 1 to 512 characters".into(),
        ));
    }
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO principals (id, tenant_id, app_id, kind, external_ref) \
         VALUES ($1, $2, $3, 'user', $4) \
         ON CONFLICT (app_id, external_ref) WHERE kind = 'user' \
         DO UPDATE SET external_ref = EXCLUDED.external_ref \
         RETURNING id",
    )
    .bind(Uuid::now_v7())
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .bind(user_ref)
    .fetch_one(&mut **tx)
    .await?;
    Ok(id)
}

impl Store {
    /// Returns the stable internal sap user id for an app's user reference,
    /// creating the mapping if it does not exist.
    pub async fn resolve_app_user(
        &self,
        owner: ResourceOwner,
        user_ref: &str,
    ) -> Result<Uuid, StoreError> {
        let mut tx = self.pool.begin().await?;
        let id = resolve_app_user_in_tx(&mut tx, owner, user_ref).await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Appends one usage record and updates hourly/daily rollups.
    ///
    /// Duplicate idempotency keys are a no-op; returns the inserted record id or
    /// `None` when the record already existed.
    pub async fn append_usage_record(
        &self,
        record: &NewUsageRecord,
    ) -> Result<Option<i64>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let id = append_usage_tx(&mut tx, record).await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Appends several usage records atomically.
    pub async fn append_usage_records(
        &self,
        records: &[NewUsageRecord],
    ) -> Result<usize, StoreError> {
        let mut tx = self.pool.begin().await?;
        let mut inserted = 0_usize;
        for record in records {
            if append_usage_tx(&mut tx, record).await?.is_some() {
                inserted += 1;
            }
        }
        tx.commit().await?;
        Ok(inserted)
    }

    /// Rebuilds hourly and daily rollups from detail records, optionally for a
    /// bounded `occurred_at` range.
    pub async fn rebuild_usage_rollups(
        &self,
        from: Option<&str>,
        to: Option<&str>,
    ) -> Result<UsageRollupRebuild, StoreError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("LOCK TABLE usage_rollups IN EXCLUSIVE MODE")
            .execute(&mut *tx)
            .await?;
        let hourly = rebuild_for_granularity(&mut tx, "hour", from, to).await?;
        let daily = rebuild_for_granularity(&mut tx, "day", from, to).await?;
        tx.commit().await?;
        Ok(UsageRollupRebuild { hourly, daily })
    }

    /// Deletes detail records older than `retention`.
    pub async fn prune_usage_detail(&self, retention: Duration) -> Result<u64, StoreError> {
        self.prune_usage_detail_scoped(retention, None).await
    }

    /// Deletes detail records older than `retention` for one tenant.
    pub async fn prune_usage_detail_for_tenant(
        &self,
        retention: Duration,
        tenant_id: TenantId,
    ) -> Result<u64, StoreError> {
        self.prune_usage_detail_scoped(retention, Some(tenant_id))
            .await
    }

    async fn prune_usage_detail_scoped(
        &self,
        retention: Duration,
        tenant_id: Option<TenantId>,
    ) -> Result<u64, StoreError> {
        if retention.is_zero() {
            return Ok(0);
        }
        let retention_ms = i64::try_from(retention.as_millis())
            .map_err(|_| StoreError::Validation("usage retention is too long".into()))?;
        let result = sqlx::query(
            "DELETE FROM usage_records \
             WHERE occurred_at < now() - ($1 * interval '1 millisecond') \
               AND ($2::uuid IS NULL OR tenant_id = $2)",
        )
        .bind(retention_ms)
        .bind(tenant_id.map(|id| id.0))
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Deletes rollup rows whose bucket starts older than `retention`.
    pub async fn prune_usage_rollups(&self, retention: Duration) -> Result<u64, StoreError> {
        self.prune_usage_rollups_scoped(retention, None).await
    }

    /// Deletes rollup rows older than `retention` for one tenant.
    pub async fn prune_usage_rollups_for_tenant(
        &self,
        retention: Duration,
        tenant_id: TenantId,
    ) -> Result<u64, StoreError> {
        self.prune_usage_rollups_scoped(retention, Some(tenant_id))
            .await
    }

    async fn prune_usage_rollups_scoped(
        &self,
        retention: Duration,
        tenant_id: Option<TenantId>,
    ) -> Result<u64, StoreError> {
        if retention.is_zero() {
            return Ok(0);
        }
        let retention_ms = i64::try_from(retention.as_millis())
            .map_err(|_| StoreError::Validation("usage retention is too long".into()))?;
        let result = sqlx::query(
            "DELETE FROM usage_rollups \
             WHERE bucket_start < now() - ($1 * interval '1 millisecond') \
               AND ($2::uuid IS NULL OR tenant_id = $2)",
        )
        .bind(retention_ms)
        .bind(tenant_id.map(|id| id.0))
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Prunes detail and rollup rows with independently configured retention.
    pub async fn prune_usage_retention(
        &self,
        detail_retention: Duration,
        rollup_retention: Duration,
    ) -> Result<(u64, u64), StoreError> {
        let detail = self.prune_usage_detail(detail_retention).await?;
        let rollups = self.prune_usage_rollups(rollup_retention).await?;
        Ok((detail, rollups))
    }
}

async fn rebuild_for_granularity(
    tx: &mut Transaction<'_, Postgres>,
    granularity: &str,
    from: Option<&str>,
    to: Option<&str>,
) -> Result<u64, StoreError> {
    sqlx::query(
        "DELETE FROM usage_rollups \
         WHERE granularity = $1 \
           AND ($2::timestamptz IS NULL OR bucket_start >= \
                date_trunc($1, $2::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC') \
           AND ($3::timestamptz IS NULL OR bucket_start <= \
                date_trunc($1, $3::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC')",
    )
    .bind(granularity)
    .bind(from)
    .bind(to)
    .execute(&mut **tx)
    .await?;
    let result = sqlx::query(
        "INSERT INTO usage_rollups \
         (granularity, bucket_start, tenant_id, app_id, app_user_id, recording_id, \
          operation, dimension, quality, billable, overhead_cause, destination, \
          network_class, request_type, direction, resource_kind, model, machine, \
          amount, record_count) \
         SELECT $1, \
                CASE WHEN $1 = 'hour' \
                     THEN date_trunc('hour', occurred_at AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' \
                     ELSE date_trunc('day', occurred_at AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' \
                END, \
                tenant_id, app_id, app_user_id, recording_id, operation, dimension, \
                quality, billable, overhead_cause, destination, network_class, request_type, \
                direction, resource_kind, model, machine, SUM(amount), COUNT(*) \
         FROM usage_records \
         WHERE ($2::timestamptz IS NULL OR occurred_at >= \
                date_trunc($1, $2::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC') \
           AND ($3::timestamptz IS NULL OR occurred_at < \
                date_trunc($1, $3::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' \
                + CASE WHEN $1 = 'hour' THEN interval '1 hour' ELSE interval '1 day' END) \
         GROUP BY tenant_id, app_id, app_user_id, recording_id, operation, dimension, \
                  quality, billable, overhead_cause, destination, network_class, \
                  request_type, direction, resource_kind, model, machine, \
                  CASE WHEN $1 = 'hour' \
                       THEN date_trunc('hour', occurred_at AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' \
                       ELSE date_trunc('day', occurred_at AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' \
                  END",
    )
    .bind(granularity)
    .bind(from)
    .bind(to)
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected())
}

pub(crate) async fn append_usage_tx(
    tx: &mut Transaction<'_, Postgres>,
    record: &NewUsageRecord,
) -> Result<Option<i64>, StoreError> {
    validate_record(record)?;
    if record.idempotency_key.is_empty()
        || record.idempotency_key.chars().count() > 512
        || record.operation.trim().is_empty()
        || record.operation.chars().count() > 128
        || record.dimension.trim().is_empty()
        || record.dimension.chars().count() > 64
    {
        return Err(StoreError::Validation("invalid usage record".into()));
    }
    if !record.amount.is_finite() {
        return Err(StoreError::Validation("usage amount must be finite".into()));
    }
    if record.entry_kind == UsageEntryKind::Usage && record.amount < 0.0 {
        return Err(StoreError::Validation(
            "usage amount must not be negative".into(),
        ));
    }
    if record.attempt < 0 {
        return Err(StoreError::Validation(
            "usage attempt must not be negative".into(),
        ));
    }
    let shared_overhead = record.tenant_id == SHARED_OVERHEAD_TENANT_ID;
    if shared_overhead && record.billing.billable() {
        return Err(StoreError::Validation(
            "shared overhead tenant requires non-billable overhead usage".into(),
        ));
    }
    if !shared_overhead && record.app_id.is_none() {
        return Err(StoreError::Validation(
            "usage record requires an app".into(),
        ));
    }
    if shared_overhead && record.user_ref.is_some() {
        return Err(StoreError::Validation(
            "shared overhead usage cannot have a user reference".into(),
        ));
    }
    let owner = record.app_id.map(|app_id| ResourceOwner {
        tenant_id: record.tenant_id,
        app_id,
    });

    let mut session_id = record.session_id;
    let mut recording_id = record.recording_id;
    let mut conversation_id = record.conversation_id;
    let mut user_ref = record.user_ref.clone();
    let mut app_user_id = record.app_user_id;

    if let Some(owner) = owner {
        if let Some(job_id) = record.job_id
            && (session_id.is_none() || user_ref.is_none() || app_user_id.is_none())
        {
            let row = sqlx::query(
                "SELECT session_id, user_ref FROM jobs \
                 WHERE id = $1 AND tenant_id = $2 AND app_id = $3",
            )
            .bind(job_id)
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_optional(&mut **tx)
            .await?;
            if let Some(row) = row {
                if session_id.is_none() {
                    session_id = row.try_get("session_id")?;
                }
                if user_ref.is_none() && app_user_id.is_none() {
                    user_ref = row.try_get("user_ref")?;
                }
            }
        }
        if let Some(sid) = session_id
            && (recording_id.is_none()
                || conversation_id.is_none()
                || (user_ref.is_none() && app_user_id.is_none()))
        {
            let row = sqlx::query(
                "SELECT s.user_ref, r.id AS recording_id, c.id AS conversation_id \
                 FROM sessions s \
                 LEFT JOIN recordings r ON r.session_id = s.id \
                      AND r.tenant_id = s.tenant_id AND r.app_id = s.app_id \
                 LEFT JOIN conversations c ON c.session_id = s.id \
                      AND c.tenant_id = s.tenant_id AND c.app_id = s.app_id \
                 WHERE s.id = $1 AND s.tenant_id = $2 AND s.app_id = $3",
            )
            .bind(sid)
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_optional(&mut **tx)
            .await?;
            if let Some(row) = row {
                if recording_id.is_none() {
                    recording_id = row.try_get("recording_id")?;
                }
                if conversation_id.is_none() {
                    conversation_id = row.try_get("conversation_id")?;
                }
                if user_ref.is_none() && app_user_id.is_none() {
                    user_ref = row.try_get("user_ref")?;
                }
            }
        }

        if app_user_id.is_none()
            && let Some(user_ref) = user_ref.as_deref()
        {
            app_user_id = Some(resolve_app_user_in_tx(tx, owner, user_ref).await?);
        }
    }

    let (resource_kind, resource_id) = resolve_resource(
        record.resource_kind.as_deref(),
        record.resource_id,
        recording_id,
        conversation_id,
        session_id,
        record.job_id,
    )?;
    if !RESOURCE_KINDS.contains(&resource_kind.as_str()) {
        return Err(StoreError::Validation("unknown usage resource kind".into()));
    }

    let billable = record.billing.billable();
    let overhead_cause = record.billing.overhead_cause().map(OverheadCause::as_str);
    let inserted = sqlx::query(
        "INSERT INTO usage_records \
         (idempotency_key, entry_kind, corrects_id, correction_reason, occurred_at, \
          tenant_id, app_id, app_user_id, oauth_client_id, resource_kind, resource_id, \
          recording_id, session_id, conversation_id, job_id, stage, attempt, operation, \
          dimension, amount, quality, billable, overhead_cause, machine, model, \
          model_version, trace_id, error_type, destination, network_class, request_type, \
          direction) \
         VALUES ($1, $2, $3, $4, COALESCE($5::timestamptz, now()), $6, $7, $8, $9, $10, \
                 $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23, $24, \
                 $25, $26, $27, $28, $29, $30, $31, $32) \
         ON CONFLICT (tenant_id, idempotency_key, dimension) DO NOTHING \
         RETURNING id",
    )
    .bind(&record.idempotency_key)
    .bind(record.entry_kind.as_str())
    .bind(record.corrects_id)
    .bind(&record.correction_reason)
    .bind(&record.occurred_at)
    .bind(record.tenant_id.0)
    .bind(record.app_id.map(|app| app.0))
    .bind(app_user_id)
    .bind(record.oauth_client_id)
    .bind(&resource_kind)
    .bind(resource_id)
    .bind(recording_id)
    .bind(session_id)
    .bind(conversation_id)
    .bind(record.job_id)
    .bind(&record.stage)
    .bind(record.attempt)
    .bind(&record.operation)
    .bind(&record.dimension)
    .bind(record.amount)
    .bind(record.quality.as_str())
    .bind(billable)
    .bind(overhead_cause)
    .bind(&record.machine)
    .bind(&record.model)
    .bind(&record.model_version)
    .bind(&record.trace_id)
    .bind(&record.error_type)
    .bind(&record.destination)
    .bind(record.network_class.map(NetworkClass::as_str))
    .bind(record.request_type.map(ObjectRequestKind::as_str))
    .bind(record.direction.map(NetworkDirection::as_str))
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = inserted else {
        return Ok(None);
    };
    let id: i64 = row.try_get("id")?;
    update_rollup(tx, id, "hour").await?;
    update_rollup(tx, id, "day").await?;
    Ok(Some(id))
}

fn validate_record(record: &NewUsageRecord) -> Result<(), StoreError> {
    if record.entry_kind == UsageEntryKind::Correction && record.correction_reason.is_none() {
        return Err(StoreError::Validation(
            "usage correction requires a reason".into(),
        ));
    }
    if !record.billing.billable() && record.billing.overhead_cause().is_none() {
        return Err(StoreError::Validation(
            "non-billable usage requires an overhead cause".into(),
        ));
    }
    Ok(())
}

fn resolve_resource(
    kind: Option<&str>,
    id: Option<Uuid>,
    recording_id: Option<Uuid>,
    conversation_id: Option<Uuid>,
    session_id: Option<Uuid>,
    job_id: Option<Uuid>,
) -> Result<(String, Option<Uuid>), StoreError> {
    let derived = if recording_id.is_some() {
        Some(("recording", recording_id))
    } else if conversation_id.is_some() {
        Some(("conversation", conversation_id))
    } else if session_id.is_some() {
        Some(("session", session_id))
    } else if job_id.is_some() {
        Some(("job", job_id))
    } else {
        None
    };
    match (kind, id) {
        (Some(kind), Some(id)) => Ok((kind.to_owned(), Some(id))),
        (Some(kind), None) => {
            let id = match kind {
                "recording" => recording_id,
                "conversation" => conversation_id,
                "session" => session_id,
                "job" => job_id,
                _ => None,
            };
            Ok((kind.to_owned(), id))
        }
        (None, id) => {
            if id.is_some() {
                return Err(StoreError::Validation(
                    "usage resource id requires a resource kind".into(),
                ));
            }
            match derived {
                Some((kind, id)) => Ok((kind.to_owned(), id)),
                None => Ok(("system".into(), None)),
            }
        }
    }
}

async fn update_rollup(
    tx: &mut Transaction<'_, Postgres>,
    record_id: i64,
    granularity: &str,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO usage_rollups \
         (granularity, bucket_start, tenant_id, app_id, app_user_id, recording_id, \
          operation, dimension, quality, billable, overhead_cause, destination, \
          network_class, request_type, direction, resource_kind, model, machine, \
          amount, record_count) \
         SELECT $2, \
                CASE WHEN $2 = 'hour' \
                     THEN date_trunc('hour', occurred_at AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' \
                     ELSE date_trunc('day', occurred_at AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' \
                END, \
                tenant_id, app_id, app_user_id, recording_id, operation, dimension, \
                quality, billable, overhead_cause, destination, network_class, request_type, \
                direction, resource_kind, model, machine, amount, 1 \
         FROM usage_records WHERE id = $1 \
         ON CONFLICT (granularity, bucket_start, tenant_id, app_id, app_user_id, \
                      recording_id, operation, dimension, quality, billable, overhead_cause, \
                      destination, network_class, request_type, direction, resource_kind, \
                      model, machine) \
         DO UPDATE SET amount = usage_rollups.amount + EXCLUDED.amount, \
                       record_count = usage_rollups.record_count + EXCLUDED.record_count, \
                       updated_at = now()",
    )
    .bind(record_id)
    .bind(granularity)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
