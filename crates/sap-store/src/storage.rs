//! Storage lifecycle, object-request, network, temporary-disk, and shared-overhead metering.

use sap_domain::{
    AppId, NetworkClass, NetworkDirection, ObjectRequestKind, ResourceOwner, SessionId, TenantId,
    UsageQuality, usage_dimensions,
};
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use crate::ledger::{NewUsageRecord, append_usage_tx};
use crate::{Store, StoreError};

/// Kind of object whose lifetime is metered in `storage_objects`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageObjectKind {
    /// A completed audio object from `audio_objects`.
    Audio,
    /// A staged session input chunk from `session_chunks`.
    SessionChunk,
}

impl StorageObjectKind {
    /// Stable database string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Audio => "audio",
            Self::SessionChunk => "session_chunk",
        }
    }

    /// Parses a stored kind string.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "audio" => Some(Self::Audio),
            "session_chunk" => Some(Self::SessionChunk),
            _ => None,
        }
    }
}

/// Why a storage object stopped being stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageDeletionSource {
    /// Deleted through a platform operation.
    Internal,
    /// Missing from the destination during a periodic lifecycle check.
    ExternalLifecycle,
    /// Deleted as part of tenant deletion.
    TenantDeletion,
    /// Deleted as part of an app-scoped user privacy deletion.
    PrivacyDeletion,
    /// Deleted by retention pruning.
    Retention,
    /// An incomplete multipart upload ended or was aborted.
    MultipartAborted,
}

impl StorageDeletionSource {
    /// Stable database string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Internal => "internal",
            Self::ExternalLifecycle => "external_lifecycle",
            Self::TenantDeletion => "tenant_deletion",
            Self::PrivacyDeletion => "privacy_deletion",
            Self::Retention => "retention",
            Self::MultipartAborted => "multipart_aborted",
        }
    }
}

/// A durable storage object record kept after content deletion for billing.
#[derive(Debug, Clone)]
pub struct StorageObjectRecord {
    /// Stable storage record id.
    pub id: Uuid,
    /// Original audio object id, when the record came from `audio_objects`.
    pub object_id: Option<Uuid>,
    /// Owning tenant.
    pub tenant_id: TenantId,
    /// Owning app.
    pub app_id: AppId,
    /// App-local user reference, when supplied.
    pub user_ref: Option<String>,
    /// Session attribution.
    pub session_id: Option<Uuid>,
    /// Recording attribution.
    pub recording_id: Option<Uuid>,
    /// Destination name.
    pub destination: String,
    /// Key inside the destination.
    pub object_key: String,
    /// Object kind.
    pub kind: StorageObjectKind,
    /// Stored size in bytes.
    pub size_bytes: i64,
    /// Active or deleted.
    pub status: String,
    /// Creation time as RFC 3339 text.
    pub created_at: String,
    /// Last time the object was observed present.
    pub last_seen_at: String,
    /// Last time byte-hours were settled.
    pub last_metered_at: String,
    /// Effective deletion time, when deleted.
    pub deleted_at: Option<String>,
    /// Deletion source, when deleted.
    pub deletion_source: Option<String>,
    /// Expected external lifecycle expiry, when configured.
    pub lifecycle_expected_at: Option<String>,
}

/// One active multipart upload whose incomplete bytes are metered.
#[derive(Debug, Clone)]
pub struct MultipartUploadRecord {
    /// Stable record id.
    pub id: Uuid,
    /// Owning tenant.
    pub tenant_id: TenantId,
    /// Owning app.
    pub app_id: AppId,
    /// App-local user reference.
    pub user_ref: Option<String>,
    /// Session attribution.
    pub session_id: Option<Uuid>,
    /// Recording attribution.
    pub recording_id: Option<Uuid>,
    /// Destination name.
    pub destination: String,
    /// Target object key.
    pub object_key: String,
    /// Provider multipart upload id.
    pub upload_id: String,
    /// Bytes uploaded so far.
    pub size_bytes: i64,
    /// Active, completed, or aborted.
    pub status: String,
    /// Last activity time as RFC 3339 text.
    pub last_activity_at: String,
    /// Last settled time as RFC 3339 text.
    pub last_metered_at: String,
}

/// Result of settling byte-hour usage.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StorageSettlement {
    /// Storage object records settled.
    pub objects: u64,
    /// Multipart upload records settled.
    pub multipart: u64,
    /// Total byte-hours written by this settlement.
    pub byte_hours: f64,
}

/// Result of correcting a storage object's deletion time.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StorageDeletionOutcome {
    /// Storage record id.
    pub storage_id: Option<Uuid>,
    /// Effective deletion timestamp used for billing.
    pub deleted_at: Option<String>,
    /// Signed byte-hours correction appended (negative when over-accrued).
    pub corrected_byte_hours: f64,
}

/// One object-storage request to record in the ledger.
#[derive(Debug, Clone)]
pub struct StorageRequestUsage {
    /// Owning tenant and app.
    pub owner: ResourceOwner,
    /// App-local user reference.
    pub user_ref: Option<String>,
    /// Session attribution.
    pub session_id: Option<Uuid>,
    /// Recording attribution.
    pub recording_id: Option<Uuid>,
    /// Destination name.
    pub destination: String,
    /// Object key.
    pub object_key: String,
    /// Request kind.
    pub request_type: ObjectRequestKind,
    /// Number of requests (normally one).
    pub count: f64,
    /// Network bytes moved by this request, when remote.
    pub transfer_bytes: u64,
    /// Direction of the network transfer, when remote.
    pub transfer_direction: Option<NetworkDirection>,
    /// Destination network class, when remote.
    pub network_class: Option<NetworkClass>,
    /// Stable idempotency key for this request event.
    pub idempotency_key: String,
    /// Optional RFC 3339 occurrence timestamp.
    pub occurred_at: Option<String>,
    /// Machine or replica identifier.
    pub machine: Option<String>,
}

/// One network transfer to record in the ledger.
#[derive(Debug, Clone)]
pub struct NetworkTransfer {
    /// Owning tenant and app.
    pub owner: ResourceOwner,
    /// Transfer category (`upload`, `download`, `websocket`, `webhook`, `model_call`, `speaker_source`).
    pub category: String,
    /// Direction relative to the server.
    pub direction: NetworkDirection,
    /// Destination network class.
    pub class: NetworkClass,
    /// Bytes transferred.
    pub bytes: u64,
    /// Destination name or non-sensitive host when relevant.
    pub destination: Option<String>,
    /// App-local user reference.
    pub user_ref: Option<String>,
    /// Job attribution.
    pub job_id: Option<Uuid>,
    /// Session attribution.
    pub session_id: Option<Uuid>,
    /// Recording attribution.
    pub recording_id: Option<Uuid>,
    /// Conversation attribution.
    pub conversation_id: Option<Uuid>,
    /// Stable idempotency key.
    pub idempotency_key: String,
    /// Optional RFC 3339 occurrence timestamp.
    pub occurred_at: Option<String>,
    /// Machine or replica identifier.
    pub machine: Option<String>,
    /// Model identifier, when a model call.
    pub model: Option<String>,
    /// Measured or estimated measurement quality.
    pub quality: UsageQuality,
}

/// Temporary audio disk usage attributed to one job.
#[derive(Debug, Clone)]
pub struct TemporaryDiskUsage {
    /// Owning tenant and app.
    pub owner: ResourceOwner,
    /// App-local user reference.
    pub user_ref: Option<String>,
    /// Job attribution.
    pub job_id: Option<Uuid>,
    /// Session attribution.
    pub session_id: Option<Uuid>,
    /// Recording attribution.
    pub recording_id: Option<Uuid>,
    /// Bytes held on temporary disk.
    pub bytes: u64,
    /// Interval start as RFC 3339 text.
    pub started_at: String,
    /// Interval end as RFC 3339 text.
    pub ended_at: String,
    /// Optional stable idempotency key.
    pub idempotency_key: Option<String>,
    /// Machine identifier.
    pub machine: Option<String>,
}

impl Store {
    /// Pre-registers a storage object before its bytes are written so requests made
    /// during the upload can be attributed to the owner. The metadata trigger updates
    /// this row with the final object id and size.
    #[allow(clippy::too_many_arguments)]
    pub async fn begin_storage_object(
        &self,
        owner: ResourceOwner,
        user_ref: Option<&str>,
        destination: &str,
        object_key: &str,
        kind: StorageObjectKind,
        session_id: Option<SessionId>,
        recording_id: Option<Uuid>,
    ) -> Result<Uuid, StoreError> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO storage_objects \
             (id, tenant_id, app_id, user_ref, session_id, recording_id, destination, \
              object_key, kind, size_bytes, status, created_at, last_seen_at, last_metered_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 0, 'active', now(), now(), now()) \
             ON CONFLICT (destination, object_key, kind) DO UPDATE SET \
                tenant_id = EXCLUDED.tenant_id, app_id = EXCLUDED.app_id, \
                user_ref = COALESCE(EXCLUDED.user_ref, storage_objects.user_ref), \
                session_id = COALESCE(EXCLUDED.session_id, storage_objects.session_id), \
                recording_id = COALESCE(EXCLUDED.recording_id, storage_objects.recording_id), \
                status = CASE WHEN storage_objects.status = 'deleted' THEN 'active' ELSE storage_objects.status END, \
                deleted_at = CASE WHEN storage_objects.status = 'deleted' THEN NULL ELSE storage_objects.deleted_at END, \
                deletion_source = CASE WHEN storage_objects.status = 'deleted' THEN NULL ELSE storage_objects.deletion_source END, \
                created_at = CASE WHEN storage_objects.status = 'deleted' THEN now() ELSE storage_objects.created_at END, \
                last_seen_at = now(), \
                last_metered_at = CASE WHEN storage_objects.status = 'deleted' THEN now() ELSE storage_objects.last_metered_at END \
             RETURNING id",
        )
        .bind(id)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .bind(session_id.map(|id| id.0))
        .bind(recording_id)
        .bind(destination)
        .bind(object_key)
        .bind(kind.as_str())
        .fetch_one(&self.pool)
        .await
        .map(|_| id)
        .map_err(StoreError::from)
    }

    /// Marks a pre-registered object that was never written as deleted with zero lifetime.
    pub async fn abort_storage_object(
        &self,
        destination: &str,
        object_key: &str,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "UPDATE storage_objects \
             SET status = 'deleted', deleted_at = now(), deletion_source = 'internal', \
                 last_metered_at = LEAST(last_metered_at, now()) \
             WHERE destination = $1 AND object_key = $2 AND status = 'active' AND size_bytes = 0",
        )
        .bind(destination)
        .bind(object_key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Returns the storage accounting record for a destination key.
    pub async fn storage_object_by_key(
        &self,
        destination: &str,
        object_key: &str,
    ) -> Result<Option<StorageObjectRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT id, object_id, tenant_id, app_id, user_ref, session_id, recording_id, \
                    destination, object_key, kind, size_bytes, status, \
                    to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS created_at, \
                    to_char(last_seen_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS last_seen_at, \
                    to_char(last_metered_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS last_metered_at, \
                    to_char(deleted_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS deleted_at, \
                    deletion_source, \
                    to_char(lifecycle_expected_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS lifecycle_expected_at \
             FROM storage_objects \
             WHERE destination = $1 AND object_key = $2 \
             ORDER BY (status = 'active') DESC, created_at DESC LIMIT 1",
        )
        .bind(destination)
        .bind(object_key)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(storage_object_from_row).transpose()
    }

    /// Returns active storage objects for a periodic external lifecycle check.
    pub async fn active_storage_objects(
        &self,
        limit: i64,
    ) -> Result<Vec<StorageObjectRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, object_id, tenant_id, app_id, user_ref, session_id, recording_id, \
                    destination, object_key, kind, size_bytes, status, \
                    to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS created_at, \
                    to_char(last_seen_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS last_seen_at, \
                    to_char(last_metered_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS last_metered_at, \
                    to_char(deleted_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS deleted_at, \
                    deletion_source, \
                    to_char(lifecycle_expected_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS lifecycle_expected_at \
             FROM storage_objects WHERE status = 'active' \
             ORDER BY last_seen_at ASC, id ASC LIMIT $1",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(storage_object_from_row).collect()
    }

    /// Records that an active storage object was observed present at `seen_at`.
    pub async fn touch_storage_object(
        &self,
        id: Uuid,
        seen_at: Option<&str>,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "UPDATE storage_objects \
             SET last_seen_at = GREATEST(last_seen_at, COALESCE($2::timestamptz, now())) \
             WHERE id = $1 AND status = 'active'",
        )
        .bind(id)
        .bind(seen_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Applies an expected external lifecycle policy to active objects in a destination.
    pub async fn set_storage_lifecycle_policy(
        &self,
        destination: &str,
        lifetime_seconds: i64,
    ) -> Result<u64, StoreError> {
        if lifetime_seconds <= 0 {
            return Err(StoreError::Validation(
                "storage lifecycle must be positive".into(),
            ));
        }
        let result = sqlx::query(
            "UPDATE storage_objects \
             SET lifecycle_expected_at = created_at + ($2 * interval '1 second') \
             WHERE destination = $1 AND status = 'active'",
        )
        .bind(destination)
        .bind(lifetime_seconds)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Marks an externally deleted object (detected by a periodic check).
    ///
    /// The effective deletion time is the expected lifecycle expiry when it has already
    /// passed, otherwise the last time the object was observed present.
    pub async fn mark_storage_object_missing(
        &self,
        id: Uuid,
    ) -> Result<Option<StorageDeletionOutcome>, StoreError> {
        let effective: Option<String> = sqlx::query_scalar(
            "SELECT to_char( \
                CASE WHEN lifecycle_expected_at IS NOT NULL AND lifecycle_expected_at <= now() \
                     THEN lifecycle_expected_at \
                     ELSE COALESCE(last_seen_at, now()) END AT TIME ZONE 'UTC', \
                'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') \
             FROM storage_objects WHERE id = $1 AND status = 'active'",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(effective) = effective else {
            return Ok(None);
        };
        let outcome = self
            .mark_storage_object_deleted(
                id,
                StorageDeletionSource::ExternalLifecycle,
                Some(&effective),
                None,
            )
            .await?;
        Ok(Some(outcome))
    }

    /// Marks a storage object deleted at an effective timestamp, correcting any
    /// byte-hours already accrued past that timestamp with an append-only correction.
    pub async fn mark_storage_object_deleted(
        &self,
        id: Uuid,
        source: StorageDeletionSource,
        deleted_at: Option<&str>,
        occurred_at: Option<&str>,
    ) -> Result<StorageDeletionOutcome, StoreError> {
        let mut tx = self.pool.begin().await?;
        let outcome =
            mark_storage_object_deleted_tx(&mut tx, id, source, deleted_at, occurred_at).await?;
        tx.commit().await?;
        Ok(outcome)
    }

    /// Marks the active metering row for a destination key missing after a storage
    /// read or delete observed `not found`. Already-deleted rows keep their earlier
    /// actual deletion time and source.
    pub async fn mark_storage_object_missing_by_key(
        &self,
        destination: &str,
        object_key: &str,
    ) -> Result<Option<StorageDeletionOutcome>, StoreError> {
        let id: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM storage_objects \
             WHERE destination = $1 AND object_key = $2 AND status = 'active' \
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(destination)
        .bind(object_key)
        .fetch_optional(&self.pool)
        .await?;
        let Some(id) = id else {
            return Ok(None);
        };
        self.mark_storage_object_missing(id).await
    }

    /// Marks an active destination key deleted at `deleted_at` with `source`.
    pub async fn mark_storage_object_deleted_by_key(
        &self,
        destination: &str,
        object_key: &str,
        source: StorageDeletionSource,
        deleted_at: Option<&str>,
        occurred_at: Option<&str>,
    ) -> Result<Option<StorageDeletionOutcome>, StoreError> {
        let id: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM storage_objects \
             WHERE destination = $1 AND object_key = $2 AND status = 'active' \
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(destination)
        .bind(object_key)
        .fetch_optional(&self.pool)
        .await?;
        let Some(id) = id else {
            return Ok(None);
        };
        let mut tx = self.pool.begin().await?;
        let outcome =
            mark_storage_object_deleted_tx(&mut tx, id, source, deleted_at, occurred_at).await?;
        tx.commit().await?;
        Ok(Some(outcome))
    }

    /// Returns active storage metering rows attributed to one app user reference.
    pub async fn active_storage_objects_for_user(
        &self,
        owner: ResourceOwner,
        user_ref: &str,
    ) -> Result<Vec<StorageObjectRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, object_id, tenant_id, app_id, user_ref, session_id, recording_id, \
                    destination, object_key, kind, size_bytes, status, \
                    to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS created_at, \
                    to_char(last_seen_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS last_seen_at, \
                    to_char(last_metered_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS last_metered_at, \
                    to_char(deleted_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS deleted_at, \
                    deletion_source, \
                    to_char(lifecycle_expected_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS lifecycle_expected_at \
             FROM storage_objects \
             WHERE tenant_id = $1 AND app_id = $2 AND user_ref = $3 AND status = 'active' \
             ORDER BY created_at, id",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(user_ref)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(storage_object_from_row).collect()
    }

    /// Appends one object-storage request (and optional remote transfer bytes) to the ledger.
    pub async fn record_storage_request(
        &self,
        usage: &StorageRequestUsage,
    ) -> Result<Option<i64>, StoreError> {
        let mut first_record = NewUsageRecord::new(
            usage.owner,
            "storage_object_request",
            usage_dimensions::OBJECT_REQUESTS,
            usage.count,
            UsageQuality::Measured,
        )
        .key(&usage.idempotency_key)
        .user_ref(usage.user_ref.as_deref())
        .destination(&usage.destination)
        .request_type(usage.request_type)
        .machine(usage.machine.clone().unwrap_or_default())
        .occurred_at(usage.occurred_at.clone().unwrap_or_default());
        if let Some(session_id) = usage.session_id {
            first_record = first_record.session(session_id.0);
        }
        if let Some(recording_id) = usage.recording_id {
            first_record = first_record.recording(recording_id.0);
        }
        let mut records = vec![first_record];
        if let (Some(direction), Some(class)) = (usage.transfer_direction, usage.network_class)
            && usage.transfer_bytes > 0
        {
            let mut transfer = NewUsageRecord::new(
                usage.owner,
                "network_transfer",
                usage_dimensions::NETWORK_BYTES,
                usage.transfer_bytes as f64,
                UsageQuality::Measured,
            )
            .key(&usage.idempotency_key)
            .user_ref(usage.user_ref.as_deref())
            .destination(&usage.destination)
            .direction(direction)
            .network_class(class)
            .stage_name("object_storage")
            .machine(usage.machine.clone().unwrap_or_default())
            .occurred_at(usage.occurred_at.clone().unwrap_or_default());
            if let Some(session_id) = usage.session_id {
                transfer = transfer.session(session_id.0);
            }
            if let Some(recording_id) = usage.recording_id {
                transfer = transfer.recording(recording_id.0);
            }
            records.push(transfer);
        }
        // Empty strings above mean "use now"; strip them so SQL COALESCE applies.
        for record in &mut records {
            if record.machine.as_deref() == Some("") {
                record.machine = None;
            }
            if record.occurred_at.as_deref() == Some("") {
                record.occurred_at = None;
            }
        }
        let mut tx = self.pool.begin().await?;
        let mut first = None;
        for record in &records {
            let id = append_usage_tx(&mut tx, record).await?;
            if first.is_none() {
                first = id;
            }
        }
        tx.commit().await?;
        Ok(first)
    }

    /// Records the ledger record for one audio-store event using the registered
    /// storage object attribution for `destination` + `object_key`.
    #[allow(clippy::too_many_arguments)]
    pub async fn record_audio_store_request(
        &self,
        destination: &str,
        object_key: &str,
        request_type: ObjectRequestKind,
        transfer_bytes: u64,
        transfer_direction: Option<NetworkDirection>,
        network_class: Option<NetworkClass>,
        machine: Option<&str>,
        occurred_at: Option<&str>,
    ) -> Result<(), StoreError> {
        let record = match self.storage_object_by_key(destination, object_key).await? {
            Some(record) => Some(record),
            None if request_type == ObjectRequestKind::List => {
                let pattern = if object_key.is_empty() {
                    "%".to_owned()
                } else {
                    format!("{object_key}%")
                };
                let row = sqlx::query(
                    "SELECT id, destination, object_key, kind, tenant_id, app_id, user_ref, \
                            session_id, recording_id, lifecycle_seconds, size_bytes, \
                            created_at, last_request_at, external_lifecycle_at \
                     FROM storage_objects \
                     WHERE destination = $1 AND object_key LIKE $2 \
                     ORDER BY created_at LIMIT 1",
                )
                .bind(destination)
                .bind(pattern)
                .fetch_optional(&self.pool)
                .await?;
                row.as_ref().map(storage_object_from_row).transpose()?
            }
            None => None,
        };
        let Some(record) = record else {
            return Ok(());
        };
        let owner = ResourceOwner {
            tenant_id: record.tenant_id,
            app_id: record.app_id,
        };
        self.record_storage_request(&StorageRequestUsage {
            owner,
            user_ref: record.user_ref,
            session_id: record.session_id,
            recording_id: record.recording_id,
            destination: destination.to_owned(),
            object_key: object_key.to_owned(),
            request_type,
            count: 1.0,
            transfer_bytes,
            transfer_direction,
            network_class,
            idempotency_key: format!("object_request:{}", Uuid::now_v7()),
            occurred_at: occurred_at.map(str::to_owned),
            machine: machine.map(str::to_owned),
        })
        .await?;
        Ok(())
    }

    /// Records a network transfer attributed to a tenant, app, and resource.
    pub async fn record_network_transfer(
        &self,
        transfer: &NetworkTransfer,
    ) -> Result<Option<i64>, StoreError> {
        if transfer.bytes == 0 {
            return Ok(None);
        }
        let mut record = NewUsageRecord::new(
            transfer.owner,
            "network_transfer",
            usage_dimensions::NETWORK_BYTES,
            transfer.bytes as f64,
            transfer.quality,
        )
        .key(&transfer.idempotency_key)
        .user_ref(transfer.user_ref.as_deref())
        .direction(transfer.direction)
        .network_class(transfer.class)
        .stage_name(&transfer.category);
        if let Some(destination) = &transfer.destination {
            record = record.destination(destination);
        }
        if let Some(job_id) = transfer.job_id {
            record = record.job(job_id);
        }
        if let Some(session_id) = transfer.session_id {
            record = record.session(session_id);
        }
        if let Some(recording_id) = transfer.recording_id {
            record = record.recording(recording_id);
        }
        if let Some(conversation_id) = transfer.conversation_id {
            record = record.conversation(conversation_id);
        }
        if let Some(machine) = &transfer.machine {
            record = record.machine(machine);
        }
        if let Some(model) = &transfer.model {
            record = record.model(Some(model.clone()), None);
        }
        if let Some(occurred_at) = &transfer.occurred_at {
            record = record.occurred_at(occurred_at);
        }
        self.append_usage_record(&record).await
    }

    /// Records temporary audio disk byte-hours for a job.
    pub async fn record_temporary_disk_usage(
        &self,
        usage: &TemporaryDiskUsage,
    ) -> Result<Option<i64>, StoreError> {
        let byte_hours: f64 = sqlx::query_scalar(
            "SELECT GREATEST(EXTRACT(EPOCH FROM ($2::timestamptz - $1::timestamptz)), 0) \
                    / 3600.0 * $3::double precision",
        )
        .bind(&usage.started_at)
        .bind(&usage.ended_at)
        .bind(usage.bytes as f64)
        .fetch_one(&self.pool)
        .await?;
        if byte_hours <= 0.0 {
            return Ok(None);
        }
        let key = usage
            .idempotency_key
            .clone()
            .unwrap_or_else(|| format!("temporary_disk:{}", Uuid::now_v7()));
        let mut record = NewUsageRecord::new(
            usage.owner,
            "temporary_disk",
            usage_dimensions::BYTE_HOURS,
            byte_hours,
            UsageQuality::Measured,
        )
        .key(key)
        .user_ref(usage.user_ref.as_deref())
        .destination("temporary_disk")
        .occurred_at(&usage.ended_at);
        if let Some(job_id) = usage.job_id {
            record = record.job(job_id);
        }
        if let Some(session_id) = usage.session_id {
            record = record.session(session_id);
        }
        if let Some(recording_id) = usage.recording_id {
            record = record.recording(recording_id);
        }
        if let Some(machine) = &usage.machine {
            record = record.machine(machine);
        }
        self.append_usage_record(&record).await
    }

    /// Samples shared deployment storage (database or model cache) and records the
    /// interval's byte-hours as non-billable shared overhead under the reserved
    /// system tenant. The first sample initializes the baseline and writes nothing.
    pub async fn sample_shared_storage(
        &self,
        kind: &str,
        bytes: u64,
        at: Option<&str>,
    ) -> Result<Option<i64>, StoreError> {
        if !matches!(kind, "model_cache" | "database") {
            return Err(StoreError::Validation(
                "shared storage kind must be model_cache or database".into(),
            ));
        }
        let mut tx = self.pool.begin().await?;
        let existing = sqlx::query(
            "SELECT bytes, \
                to_char(last_metered_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS last_metered_at \
             FROM shared_storage_metering WHERE kind = $1 FOR UPDATE",
        )
        .bind(kind)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(existing) = existing else {
            sqlx::query(
                "INSERT INTO shared_storage_metering (kind, bytes, last_metered_at, updated_at) \
                 VALUES ($1, $2, COALESCE($3::timestamptz, now()), now())",
            )
            .bind(kind)
            .bind(i64::try_from(bytes).unwrap_or(i64::MAX))
            .bind(at)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(None);
        };
        let previous_bytes: i64 = existing.try_get("bytes")?;
        let start: String = existing.try_get("last_metered_at")?;
        let end: String = sqlx::query_scalar(
            "SELECT to_char(COALESCE($1::timestamptz, now()) AT TIME ZONE 'UTC', \
                'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
        )
        .bind(at)
        .fetch_one(&mut *tx)
        .await?;
        let byte_hours: f64 = sqlx::query_scalar(
            "SELECT GREATEST(EXTRACT(EPOCH FROM ($2::timestamptz - $1::timestamptz)), 0) \
                    / 3600.0 * $3::double precision",
        )
        .bind(&start)
        .bind(&end)
        .bind(previous_bytes as f64)
        .fetch_one(&mut *tx)
        .await?;
        let mut id = None;
        if byte_hours > 0.0 {
            let record = NewUsageRecord::shared_overhead(
                "shared_storage",
                usage_dimensions::BYTE_HOURS,
                byte_hours,
                UsageQuality::Measured,
            )
            .key(format!("shared_storage:{kind}:{start}:{end}:byte_hours"))
            .destination(kind)
            .occurred_at(&end);
            id = append_usage_tx(&mut tx, &record).await?;
        }
        sqlx::query(
            "UPDATE shared_storage_metering \
             SET bytes = $2, last_metered_at = COALESCE($3::timestamptz, now()), updated_at = now() \
             WHERE kind = $1",
        )
        .bind(kind)
        .bind(i64::try_from(bytes).unwrap_or(i64::MAX))
        .bind(at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Returns the current Postgres database size for shared-overhead sampling.
    pub async fn database_size_bytes(&self) -> Result<u64, StoreError> {
        let size: i64 = sqlx::query_scalar("SELECT pg_database_size(current_database())")
            .fetch_one(&self.pool)
            .await?;
        Ok(u64::try_from(size).unwrap_or(0))
    }

    /// Starts tracking a multipart upload from the attribution of its storage object.
    pub async fn begin_multipart_for_object(
        &self,
        destination: &str,
        object_key: &str,
        upload_id: &str,
    ) -> Result<Option<Uuid>, StoreError> {
        let Some(object) = self.storage_object_by_key(destination, object_key).await? else {
            return Ok(None);
        };
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO storage_multipart_uploads \
             (id, tenant_id, app_id, user_ref, session_id, recording_id, destination, \
              object_key, upload_id, size_bytes, status, started_at, last_activity_at, last_metered_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 0, 'active', now(), now(), now()) \
             ON CONFLICT (destination, object_key, upload_id) DO NOTHING",
        )
        .bind(id)
        .bind(object.tenant_id.0)
        .bind(object.app_id.0)
        .bind(&object.user_ref)
        .bind(object.session_id)
        .bind(object.recording_id)
        .bind(destination)
        .bind(object_key)
        .bind(upload_id)
        .execute(&self.pool)
        .await?;
        Ok(Some(id))
    }

    /// Adds uploaded part bytes to an active multipart upload.
    pub async fn record_multipart_part(
        &self,
        destination: &str,
        object_key: &str,
        upload_id: &str,
        bytes: u64,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "UPDATE storage_multipart_uploads \
             SET size_bytes = size_bytes + $4, last_activity_at = now() \
             WHERE destination = $1 AND object_key = $2 AND upload_id = $3 AND status = 'active'",
        )
        .bind(destination)
        .bind(object_key)
        .bind(upload_id)
        .bind(i64::try_from(bytes).unwrap_or(i64::MAX))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Marks a multipart upload completed or aborted.
    pub async fn finish_multipart_upload(
        &self,
        destination: &str,
        object_key: &str,
        upload_id: &str,
        completed: bool,
        at: Option<&str>,
    ) -> Result<(), StoreError> {
        if completed {
            sqlx::query(
                "UPDATE storage_multipart_uploads \
                 SET status = 'completed', completed_at = COALESCE($4::timestamptz, now()), \
                     last_activity_at = now() \
                 WHERE destination = $1 AND object_key = $2 AND upload_id = $3 AND status = 'active'",
            )
            .bind(destination)
            .bind(object_key)
            .bind(upload_id)
            .bind(at)
            .execute(&self.pool)
            .await?;
        } else {
            sqlx::query(
                "UPDATE storage_multipart_uploads \
                 SET status = 'aborted', aborted_at = COALESCE($4::timestamptz, now()), \
                     last_activity_at = now() \
                 WHERE destination = $1 AND object_key = $2 AND upload_id = $3 AND status = 'active'",
            )
            .bind(destination)
            .bind(object_key)
            .bind(upload_id)
            .bind(at)
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }

    /// Lists active multipart uploads with no activity for at least `stale_seconds`.
    pub async fn abandoned_multipart_uploads(
        &self,
        stale_seconds: i64,
        limit: i64,
    ) -> Result<Vec<MultipartUploadRecord>, StoreError> {
        if stale_seconds <= 0 {
            return Err(StoreError::Validation(
                "multipart stale threshold must be positive".into(),
            ));
        }
        let rows = sqlx::query(
            "SELECT id, tenant_id, app_id, user_ref, session_id, recording_id, destination, \
                    object_key, upload_id, size_bytes, status, \
                    to_char(last_activity_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS last_activity_at, \
                    to_char(last_metered_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS last_metered_at \
             FROM storage_multipart_uploads \
             WHERE status = 'active' \
               AND last_activity_at < now() - ($1 * interval '1 second') \
             ORDER BY last_activity_at ASC LIMIT $2",
        )
        .bind(stale_seconds)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(multipart_from_row).collect()
    }

    /// Marks an abandoned multipart upload aborted at `at` (default now).
    pub async fn abort_multipart_upload(
        &self,
        id: Uuid,
        at: Option<&str>,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "UPDATE storage_multipart_uploads \
             SET status = 'aborted', aborted_at = COALESCE($2::timestamptz, now()), \
                 last_activity_at = now() \
             WHERE id = $1 AND status = 'active'",
        )
        .bind(id)
        .bind(at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Settles byte-hours for active/deleted storage objects and multipart uploads
    /// up to `as_of` (default now), writing ledger records idempotently.
    pub async fn settle_storage_usage(
        &self,
        as_of: Option<&str>,
    ) -> Result<StorageSettlement, StoreError> {
        let mut tx = self.pool.begin().await?;
        let mut settlement = StorageSettlement::default();

        let rows = sqlx::query(
            "WITH due AS ( \
                SELECT id, tenant_id, app_id, user_ref, session_id, recording_id, destination, \
                       object_key, kind, size_bytes, last_metered_at, \
                       LEAST(COALESCE($1::timestamptz, now()), \
                             COALESCE(deleted_at, COALESCE($1::timestamptz, now()))) AS period_end \
                FROM storage_objects \
                WHERE last_metered_at < LEAST(COALESCE($1::timestamptz, now()), \
                      COALESCE(deleted_at, COALESCE($1::timestamptz, now()))) \
                FOR UPDATE \
             ) \
             SELECT id, tenant_id, app_id, user_ref, session_id, recording_id, destination, \
                    object_key, kind, size_bytes, \
                    to_char(last_metered_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS start_text, \
                    to_char(period_end AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS end_text, \
                    GREATEST(EXTRACT(EPOCH FROM (period_end - last_metered_at)), 0) \
                        / 3600.0 * size_bytes::double precision AS byte_hours \
             FROM due ORDER BY id",
        )
        .bind(as_of)
        .fetch_all(&mut *tx)
        .await?;
        for row in rows {
            let id: Uuid = row.try_get("id")?;
            let end_text: String = row.try_get("end_text")?;
            let start_text: String = row.try_get("start_text")?;
            let byte_hours: f64 = row.try_get("byte_hours")?;
            sqlx::query(
                "UPDATE storage_objects SET last_metered_at = $2::timestamptz WHERE id = $1",
            )
            .bind(id)
            .bind(&end_text)
            .execute(&mut *tx)
            .await?;
            if byte_hours > 0.0 {
                let kind = StorageObjectKind::parse(row.try_get::<String, _>("kind")?.as_str())
                    .ok_or_else(|| StoreError::InvalidData("invalid storage object kind".into()))?;
                let owner = ResourceOwner {
                    tenant_id: TenantId(row.try_get("tenant_id")?),
                    app_id: AppId(row.try_get("app_id")?),
                };
                let mut record = NewUsageRecord::new(
                    owner,
                    "storage_audio",
                    usage_dimensions::BYTE_HOURS,
                    byte_hours,
                    UsageQuality::Measured,
                )
                .key(format!("storage:{id}:{start_text}:{end_text}:byte_hours"))
                .user_ref(row.try_get::<Option<String>, _>("user_ref")?.as_deref())
                .destination(row.try_get::<String, _>("destination")?)
                .occurred_at(&end_text);
                if let Some(session_id) = row.try_get::<Option<Uuid>, _>("session_id")? {
                    record = record.session(session_id);
                }
                if let Some(recording_id) = row.try_get::<Option<Uuid>, _>("recording_id")? {
                    record = record.recording(recording_id);
                }
                if kind == StorageObjectKind::SessionChunk {
                    record = record.stage_name("session_chunk");
                }
                append_usage_tx(&mut tx, &record).await?;
                settlement.byte_hours += byte_hours;
            }
            settlement.objects += 1;
        }

        let multipart_rows = sqlx::query(
            "WITH due AS ( \
                SELECT id, tenant_id, app_id, user_ref, session_id, recording_id, destination, \
                       object_key, upload_id, size_bytes, last_metered_at, \
                       LEAST(COALESCE($1::timestamptz, now()), \
                             COALESCE(aborted_at, completed_at, COALESCE($1::timestamptz, now()))) AS period_end \
                FROM storage_multipart_uploads \
                WHERE last_metered_at < LEAST(COALESCE($1::timestamptz, now()), \
                      COALESCE(aborted_at, completed_at, COALESCE($1::timestamptz, now()))) \
                FOR UPDATE \
             ) \
             SELECT id, tenant_id, app_id, user_ref, session_id, recording_id, destination, \
                    size_bytes, \
                    to_char(last_metered_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS start_text, \
                    to_char(period_end AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS end_text, \
                    GREATEST(EXTRACT(EPOCH FROM (period_end - last_metered_at)), 0) \
                        / 3600.0 * size_bytes::double precision AS byte_hours \
             FROM due ORDER BY id",
        )
        .bind(as_of)
        .fetch_all(&mut *tx)
        .await?;
        for row in multipart_rows {
            let id: Uuid = row.try_get("id")?;
            let end_text: String = row.try_get("end_text")?;
            let start_text: String = row.try_get("start_text")?;
            let byte_hours: f64 = row.try_get("byte_hours")?;
            sqlx::query(
                "UPDATE storage_multipart_uploads SET last_metered_at = $2::timestamptz WHERE id = $1",
            )
            .bind(id)
            .bind(&end_text)
            .execute(&mut *tx)
            .await?;
            if byte_hours > 0.0 {
                let owner = ResourceOwner {
                    tenant_id: TenantId(row.try_get("tenant_id")?),
                    app_id: AppId(row.try_get("app_id")?),
                };
                let mut record = NewUsageRecord::new(
                    owner,
                    "storage_multipart",
                    usage_dimensions::BYTE_HOURS,
                    byte_hours,
                    UsageQuality::Measured,
                )
                .key(format!(
                    "storage_multipart:{id}:{start_text}:{end_text}:byte_hours"
                ))
                .user_ref(row.try_get::<Option<String>, _>("user_ref")?.as_deref())
                .destination(row.try_get::<String, _>("destination")?)
                .stage_name("multipart")
                .occurred_at(&end_text);
                if let Some(session_id) = row.try_get::<Option<Uuid>, _>("session_id")? {
                    record = record.session(session_id);
                }
                if let Some(recording_id) = row.try_get::<Option<Uuid>, _>("recording_id")? {
                    record = record.recording(recording_id);
                }
                append_usage_tx(&mut tx, &record).await?;
                settlement.byte_hours += byte_hours;
            }
            settlement.multipart += 1;
        }

        tx.commit().await?;
        Ok(settlement)
    }
}

pub(crate) async fn mark_storage_object_deleted_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    source: StorageDeletionSource,
    deleted_at: Option<&str>,
    occurred_at: Option<&str>,
) -> Result<StorageDeletionOutcome, StoreError> {
    let row = sqlx::query(
        "SELECT tenant_id, app_id, user_ref, session_id, recording_id, destination, kind, \
                size_bytes, status, \
                to_char(deleted_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS existing_deleted_at, \
                to_char(last_metered_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS last_metered_text, \
                to_char(COALESCE($2::timestamptz, now()) AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS deleted_text, \
                GREATEST(EXTRACT(EPOCH FROM (last_metered_at - COALESCE($2::timestamptz, now()))), 0) \
                    / 3600.0 * size_bytes::double precision AS over_byte_hours, \
                (last_metered_at > COALESCE($2::timestamptz, now())) AS over_accrued \
         FROM storage_objects WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .bind(deleted_at)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Err(StoreError::NotFound("storage object not found".into()));
    };
    let status: String = row.try_get("status")?;
    if status == "deleted" {
        return Ok(StorageDeletionOutcome {
            storage_id: Some(id),
            deleted_at: row.try_get("existing_deleted_at")?,
            corrected_byte_hours: 0.0,
        });
    }
    let deleted_text: String = row.try_get("deleted_text")?;
    let over_accrued: bool = row.try_get("over_accrued")?;
    let over_byte_hours: f64 = row.try_get("over_byte_hours")?;
    let mut corrected = 0.0;
    if over_accrued && over_byte_hours > 0.0 {
        let owner = ResourceOwner {
            tenant_id: TenantId(row.try_get("tenant_id")?),
            app_id: AppId(row.try_get("app_id")?),
        };
        let operation = "storage_audio";
        let last_metered_text: String = row.try_get("last_metered_text")?;
        let occurrence: String = sqlx::query_scalar(
            "SELECT to_char(COALESCE($1::timestamptz, now()) AT TIME ZONE 'UTC', \
                'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
        )
        .bind(occurred_at)
        .fetch_one(&mut **tx)
        .await?;
        let amount = -over_byte_hours;
        let mut record = NewUsageRecord::new(
            owner,
            operation,
            usage_dimensions::BYTE_HOURS,
            amount,
            UsageQuality::Measured,
        )
        .key(format!(
            "storage_correction:{id}:{deleted_text}:{last_metered_text}:byte_hours"
        ))
        .correction(
            None,
            format!(
                "{} deletion corrected byte-hours to actual deletion",
                source.as_str()
            ),
        )
        .destination(row.try_get::<String, _>("destination")?)
        .occurred_at(&occurrence);
        if let Some(user_ref) = row.try_get::<Option<String>, _>("user_ref")? {
            record = record.user_ref(Some(&user_ref));
        }
        if let Some(session_id) = row.try_get::<Option<Uuid>, _>("session_id")? {
            record = record.session(session_id);
        }
        if let Some(recording_id) = row.try_get::<Option<Uuid>, _>("recording_id")? {
            record = record.recording(recording_id);
        }
        append_usage_tx(tx, &record).await?;
        corrected = amount;
    }
    sqlx::query(
        "UPDATE storage_objects \
         SET status = 'deleted', deleted_at = $2::timestamptz, deletion_source = $3, \
             last_metered_at = LEAST(last_metered_at, $2::timestamptz) \
         WHERE id = $1",
    )
    .bind(id)
    .bind(&deleted_text)
    .bind(source.as_str())
    .execute(&mut **tx)
    .await?;
    Ok(StorageDeletionOutcome {
        storage_id: Some(id),
        deleted_at: Some(deleted_text),
        corrected_byte_hours: corrected,
    })
}

pub(crate) fn storage_object_from_row(
    row: &sqlx::postgres::PgRow,
) -> Result<StorageObjectRecord, StoreError> {
    let kind: String = row.try_get("kind")?;
    Ok(StorageObjectRecord {
        id: row.try_get("id")?,
        object_id: row.try_get("object_id")?,
        tenant_id: TenantId(row.try_get("tenant_id")?),
        app_id: AppId(row.try_get("app_id")?),
        user_ref: row.try_get("user_ref")?,
        session_id: row.try_get("session_id")?,
        recording_id: row.try_get("recording_id")?,
        destination: row.try_get("destination")?,
        object_key: row.try_get("object_key")?,
        kind: StorageObjectKind::parse(&kind)
            .ok_or_else(|| StoreError::InvalidData(format!("invalid storage kind '{kind}'")))?,
        size_bytes: row.try_get("size_bytes")?,
        status: row.try_get("status")?,
        created_at: row.try_get("created_at")?,
        last_seen_at: row.try_get("last_seen_at")?,
        last_metered_at: row.try_get("last_metered_at")?,
        deleted_at: row.try_get("deleted_at")?,
        deletion_source: row.try_get("deletion_source")?,
        lifecycle_expected_at: row.try_get("lifecycle_expected_at")?,
    })
}

pub(crate) fn multipart_from_row(
    row: &sqlx::postgres::PgRow,
) -> Result<MultipartUploadRecord, StoreError> {
    Ok(MultipartUploadRecord {
        id: row.try_get("id")?,
        tenant_id: TenantId(row.try_get("tenant_id")?),
        app_id: AppId(row.try_get("app_id")?),
        user_ref: row.try_get("user_ref")?,
        session_id: row.try_get("session_id")?,
        recording_id: row.try_get("recording_id")?,
        destination: row.try_get("destination")?,
        object_key: row.try_get("object_key")?,
        upload_id: row.try_get("upload_id")?,
        size_bytes: row.try_get("size_bytes")?,
        status: row.try_get("status")?,
        last_activity_at: row.try_get("last_activity_at")?,
        last_metered_at: row.try_get("last_metered_at")?,
    })
}
