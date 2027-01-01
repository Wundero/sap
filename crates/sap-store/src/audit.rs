//! Append-only, hash-chained model audit records and their transactional outbox.

use std::time::Duration;

use hmac::{Hmac, KeyInit, Mac};
use sap_domain::{AppId, JobId, ResourceOwner, SessionId, TenantId};
use serde_json::{Map, Value, json};
use sha2::Sha256;
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::{Store, StoreError};

type HmacSha256 = Hmac<Sha256>;

const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";
const MAX_OUTBOX_ATTEMPTS: i32 = 10;
const SENSITIVE_KEYS: &[&str] = &[
    "hint",
    "hints",
    "keyterm",
    "keyterms",
    "keyword",
    "keywords",
    "patient",
    "patient_id",
    "patient_ref",
    "prompt",
    "speaker_id",
    "speaker_ids",
    "subject",
    "subject_ref",
    "text",
    "transcript",
    "user_ref",
];

/// One audit record to append for a model activation.
#[derive(Debug, Clone)]
pub struct NewModelAuditRecord {
    /// Session handled by the model, when applicable.
    pub session_id: Option<SessionId>,
    /// Job handled by the model, when applicable.
    pub job_id: Option<JobId>,
    /// Stable model identifier.
    pub model_id: String,
    /// Immutable model version.
    pub model_version: String,
    /// SHA-256 checksum of the model weights.
    pub model_checksum: String,
    /// Purpose or pipeline stage the model served.
    pub purpose: String,
    /// Effective compliance level.
    pub compliance_level: String,
    /// Effective zero-retention requirement.
    pub zero_retention: bool,
    /// Effective foreign-residency permission.
    pub allow_foreign_residency: bool,
    /// Whether the session compliance was loosened by an override.
    pub compliance_overridden: bool,
    /// Override reason; stored only as a keyed hash.
    pub override_reason: Option<String>,
    /// Caller or patient reference; stored only as a keyed hash.
    pub subject_ref: Option<String>,
    /// Effective inference parameters; sensitive fields are keyed-hashed.
    pub parameters: Value,
}

/// One stored, hash-chained audit record.
#[derive(Debug, Clone)]
pub struct ModelAuditRecord {
    /// Global chain position.
    pub seq: i64,
    /// Record identifier.
    pub id: Uuid,
    /// Batch identifier shared by records written together.
    pub event_id: Uuid,
    /// Owning tenant.
    pub tenant_id: TenantId,
    /// Owning app.
    pub app_id: AppId,
    /// Session handled by the model, when applicable.
    pub session_id: Option<SessionId>,
    /// Job handled by the model, when applicable.
    pub job_id: Option<JobId>,
    /// Stable model identifier.
    pub model_id: String,
    /// Immutable model version.
    pub model_version: String,
    /// SHA-256 checksum of the model weights.
    pub model_checksum: String,
    /// Purpose or pipeline stage the model served.
    pub purpose: String,
    /// Effective compliance level.
    pub compliance_level: String,
    /// Effective zero-retention requirement.
    pub zero_retention: bool,
    /// Effective foreign-residency permission.
    pub allow_foreign_residency: bool,
    /// Whether the session compliance was loosened by an override.
    pub compliance_overridden: bool,
    /// Keyed hash of the override reason, when present.
    pub override_reason_hash: Option<String>,
    /// Keyed hash of the subject/caller reference, when present.
    pub subject_hash: Option<String>,
    /// Sanitized effective inference parameters.
    pub parameters: Value,
    /// Previous record hash in the chain.
    pub prev_hash: String,
    /// Hash of this record and its predecessor.
    pub record_hash: String,
    /// RFC 3339 creation timestamp in UTC.
    pub created_at: String,
}

impl ModelAuditRecord {
    /// Returns a stable JSON representation for APIs and sink payloads.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "seq": self.seq,
            "id": self.id,
            "event_id": self.event_id,
            "session_id": self.session_id,
            "job_id": self.job_id,
            "model_id": self.model_id,
            "model_version": self.model_version,
            "checksum": self.model_checksum,
            "purpose": self.purpose,
            "compliance": {
                "level": self.compliance_level,
                "zero_retention": self.zero_retention,
                "allow_foreign_residency": self.allow_foreign_residency,
                "overridden": self.compliance_overridden,
                "override_reason_hash": self.override_reason_hash,
            },
            "subject_hash": self.subject_hash,
            "parameters": self.parameters,
            "prev_hash": self.prev_hash,
            "record_hash": self.record_hash,
            "created_at": self.created_at,
        })
    }
}

/// Filters for looking up audit records.
#[derive(Debug, Clone, Default)]
pub struct AuditQuery {
    /// Restrict to one tenant (admin reads).
    pub tenant_id: Option<TenantId>,
    /// Restrict to one app (admin reads).
    pub app_id: Option<AppId>,
    /// Restrict to one session.
    pub session_id: Option<SessionId>,
    /// Restrict to one job.
    pub job_id: Option<JobId>,
    /// Restrict to one model id.
    pub model_id: Option<String>,
    /// Restrict to one model checksum.
    pub model_checksum: Option<String>,
    /// Restrict to overridden (true) or non-overridden (false) compliance.
    pub compliance_overridden: Option<bool>,
    /// Restrict to a raw override reason, compared via its keyed hash.
    pub override_reason: Option<String>,
    /// Restrict to one purpose/stage.
    pub purpose: Option<String>,
    /// Only records created at or after this RFC 3339 timestamp.
    pub after: Option<String>,
    /// Only records created at or before this RFC 3339 timestamp.
    pub before: Option<String>,
    /// Return records with seq lower than this cursor.
    pub cursor: Option<i64>,
    /// Maximum records to return.
    pub limit: i64,
}

/// The first broken link found while verifying the audit chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditChainBreak {
    /// Chain position where verification failed.
    pub seq: i64,
    /// Record identifier, when a row exists at `seq`.
    pub record_id: Option<Uuid>,
    /// Expected previous or record hash.
    pub expected: Option<String>,
    /// Observed previous or record hash.
    pub actual: Option<String>,
    /// Plain-language reason for the failure.
    pub reason: String,
}

/// Result of verifying the append-only audit chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditVerification {
    /// Number of retained records checked.
    pub records: usize,
    /// Current chain head hash.
    pub head_hash: Option<String>,
    /// First broken link, when any.
    pub broken: Option<AuditChainBreak>,
}

impl AuditVerification {
    /// Returns whether the chain verified without breaks.
    #[must_use]
    pub const fn is_valid(&self) -> bool {
        self.broken.is_none()
    }
}

/// A claimed transactional outbox delivery.
#[derive(Debug, Clone)]
pub struct AuditOutboxEntry {
    /// Outbox row identifier.
    pub id: i64,
    /// Audit event batch identifier.
    pub event_id: Uuid,
    /// Audited record sequence number.
    pub audit_seq: i64,
    /// Sink name that receives the payload.
    pub sink: String,
    /// Record payload to export.
    pub payload: Value,
    /// Attempt count including this claim.
    pub attempts: i32,
}

/// Encodes bytes as lower-case hexadecimal.
#[must_use]
pub fn hex_encode(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(text, "{byte:02x}");
    }
    text
}

fn decode_hex(value: &str) -> Result<Vec<u8>, StoreError> {
    if !value.len().is_multiple_of(2) {
        return Err(StoreError::Configuration(
            "SAP_AUDIT_HASH_KEY must be 64 hexadecimal characters".into(),
        ));
    }
    (0..value.len() / 2)
        .map(|index| {
            u8::from_str_radix(&value[index * 2..index * 2 + 2], 16).map_err(|_| {
                StoreError::Configuration(
                    "SAP_AUDIT_HASH_KEY must be 64 hexadecimal characters".into(),
                )
            })
        })
        .collect()
}

fn env_audit_key() -> Result<Option<Vec<u8>>, StoreError> {
    let Ok(value) = std::env::var("SAP_AUDIT_HASH_KEY") else {
        return Ok(None);
    };
    if value.len() != 64 {
        return Err(StoreError::Configuration(
            "SAP_AUDIT_HASH_KEY must be 64 hexadecimal characters".into(),
        ));
    }
    Ok(Some(decode_hex(&value)?))
}

fn hmac_hex(key: &[u8], value: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(value);
    hex_encode(&mac.finalize().into_bytes())
}

/// Hashes a sensitive value with the audit key.
fn keyed_hash(key: &[u8], value: &str) -> String {
    format!("hmac-sha256:{}", hmac_hex(key, value.as_bytes()))
}

fn sanitize_parameters(key: &[u8], value: Value) -> Value {
    sanitize_value(key, None, value)
}

fn sanitize_value(key: &[u8], name: Option<&str>, value: Value) -> Value {
    if name.is_some_and(|name| SENSITIVE_KEYS.contains(&name.to_ascii_lowercase().as_str())) {
        let canonical = serde_json::to_string(&value).unwrap_or_default();
        return Value::String(keyed_hash(key, &canonical));
    }
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key_name, entry)| {
                    let sanitized = sanitize_value(key, Some(&key_name), entry);
                    (key_name, sanitized)
                })
                .collect::<Map<String, Value>>(),
        ),
        Value::Array(entries) => Value::Array(
            entries
                .into_iter()
                .map(|entry| sanitize_value(key, None, entry))
                .collect(),
        ),
        other => other,
    }
}

fn sanitize_record(
    key: &[u8],
    record: &NewModelAuditRecord,
) -> Result<SanitizedRecord, StoreError> {
    let parameters = sanitize_parameters(key, record.parameters.clone());
    let parameters_text = serde_json::to_string(&parameters)
        .map_err(|error| StoreError::InvalidData(error.to_string()))?;
    let parameters = serde_json::from_str::<Value>(&parameters_text)
        .map_err(|error| StoreError::InvalidData(error.to_string()))?;
    Ok(SanitizedRecord {
        override_reason_hash: record
            .override_reason
            .as_deref()
            .map(|reason| keyed_hash(key, reason)),
        subject_hash: record
            .subject_ref
            .as_deref()
            .map(|subject| keyed_hash(key, subject)),
        parameters,
        parameters_text,
    })
}

struct SanitizedRecord {
    override_reason_hash: Option<String>,
    subject_hash: Option<String>,
    parameters: Value,
    parameters_text: String,
}

fn missing_audit_key_error() -> StoreError {
    StoreError::Configuration(
        "SAP_AUDIT_HASH_KEY is not set and no audit hash key exists in audit_hash_keys; \
         export the deployment's SAP_AUDIT_HASH_KEY to verify or query existing audit records"
            .into(),
    )
}

async fn audit_key_read_pool(pool: &PgPool) -> Result<Vec<u8>, StoreError> {
    if let Some(key) = env_audit_key()? {
        return Ok(key);
    }
    let existing: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT key FROM audit_hash_keys WHERE id = 1")
            .fetch_optional(pool)
            .await?;
    existing.ok_or_else(missing_audit_key_error)
}

async fn audit_key_read_tx(tx: &mut Transaction<'_, Postgres>) -> Result<Vec<u8>, StoreError> {
    if let Some(key) = env_audit_key()? {
        return Ok(key);
    }
    let existing: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT key FROM audit_hash_keys WHERE id = 1")
            .fetch_optional(&mut **tx)
            .await?;
    existing.ok_or_else(missing_audit_key_error)
}

async fn audit_key_tx(tx: &mut Transaction<'_, Postgres>) -> Result<Vec<u8>, StoreError> {
    if let Some(key) = env_audit_key()? {
        return Ok(key);
    }
    let existing: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT key FROM audit_hash_keys WHERE id = 1 FOR SHARE")
            .fetch_optional(&mut **tx)
            .await?;
    if let Some(key) = existing {
        return Ok(key);
    }
    let generated = [
        Uuid::new_v4().as_bytes().to_vec(),
        Uuid::new_v4().as_bytes().to_vec(),
    ]
    .concat();
    sqlx::query("INSERT INTO audit_hash_keys (id, key) VALUES (1, $1) ON CONFLICT (id) DO NOTHING")
        .bind(&generated)
        .execute(&mut **tx)
        .await?;
    let key: Vec<u8> = sqlx::query_scalar("SELECT key FROM audit_hash_keys WHERE id = 1")
        .fetch_one(&mut **tx)
        .await?;
    Ok(key)
}

#[allow(clippy::too_many_arguments)]
fn canonical_record(
    seq: i64,
    id: Uuid,
    event_id: Uuid,
    owner: ResourceOwner,
    record: &NewModelAuditRecord,
    sanitized: &SanitizedRecord,
    prev_hash: &str,
    created_at: &str,
) -> String {
    format!(
        "sap-audit-v1\nseq={seq}\nid={id}\nevent_id={event_id}\ntenant_id={}\napp_id={}\nsession_id={}\njob_id={}\nmodel_id={}\nmodel_version={}\nmodel_checksum={}\npurpose={}\ncompliance_level={}\nzero_retention={}\nallow_foreign_residency={}\ncompliance_overridden={}\noverride_reason_hash={}\nsubject_hash={}\nparameters={}\nprev_hash={prev_hash}\ncreated_at={created_at}",
        owner.tenant_id.0,
        owner.app_id.0,
        record
            .session_id
            .map_or_else(|| "-".to_owned(), |id| id.0.to_string()),
        record
            .job_id
            .map_or_else(|| "-".to_owned(), |id| id.0.to_string()),
        record.model_id,
        record.model_version,
        record.model_checksum,
        record.purpose,
        record.compliance_level,
        record.zero_retention,
        record.allow_foreign_residency,
        record.compliance_overridden,
        sanitized.override_reason_hash.as_deref().unwrap_or("-"),
        sanitized.subject_hash.as_deref().unwrap_or("-"),
        sanitized.parameters_text,
    )
}

async fn append_sanitized_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    event_id: Uuid,
    records: &[NewModelAuditRecord],
    sanitized: &[SanitizedRecord],
    sinks: &[String],
    key: &[u8],
) -> Result<Vec<ModelAuditRecord>, StoreError> {
    sqlx::query(
        "INSERT INTO audit_chain (id, next_seq, head_hash) \
         VALUES (1, 1, $1) ON CONFLICT (id) DO NOTHING",
    )
    .bind(GENESIS_HASH)
    .execute(&mut **tx)
    .await?;
    let chain = sqlx::query("SELECT next_seq, head_hash FROM audit_chain WHERE id = 1 FOR UPDATE")
        .fetch_one(&mut **tx)
        .await?;
    let mut seq: i64 = chain.try_get("next_seq")?;
    let mut prev_hash: String = chain.try_get("head_hash")?;
    let mut stored = Vec::with_capacity(records.len());
    for (record, sanitized) in records.iter().zip(sanitized) {
        let id = Uuid::now_v7();
        let created_at: String = sqlx::query_scalar(
            "SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC', \
             'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
        )
        .fetch_one(&mut **tx)
        .await?;
        let canonical = canonical_record(
            seq,
            id,
            event_id,
            owner,
            record,
            sanitized,
            &prev_hash,
            &created_at,
        );
        let record_hash = hmac_hex(key, canonical.as_bytes());
        sqlx::query(
            "INSERT INTO model_audit_records \
             (seq, id, event_id, tenant_id, app_id, session_id, job_id, \
              model_id, model_version, model_checksum, purpose, \
              compliance_level, zero_retention, allow_foreign_residency, \
              compliance_overridden, override_reason_hash, subject_hash, \
              parameters, prev_hash, record_hash, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, \
                     $14, $15, $16, $17, $18, $19, $20, $21::text::timestamptz)",
        )
        .bind(seq)
        .bind(id)
        .bind(event_id)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(record.session_id.map(|id| id.0))
        .bind(record.job_id.map(|id| id.0))
        .bind(&record.model_id)
        .bind(&record.model_version)
        .bind(&record.model_checksum)
        .bind(&record.purpose)
        .bind(&record.compliance_level)
        .bind(record.zero_retention)
        .bind(record.allow_foreign_residency)
        .bind(record.compliance_overridden)
        .bind(&sanitized.override_reason_hash)
        .bind(&sanitized.subject_hash)
        .bind(&sanitized.parameters)
        .bind(&prev_hash)
        .bind(&record_hash)
        .bind(&created_at)
        .execute(&mut **tx)
        .await?;
        let stored_record = ModelAuditRecord {
            seq,
            id,
            event_id,
            tenant_id: owner.tenant_id,
            app_id: owner.app_id,
            session_id: record.session_id,
            job_id: record.job_id,
            model_id: record.model_id.clone(),
            model_version: record.model_version.clone(),
            model_checksum: record.model_checksum.clone(),
            purpose: record.purpose.clone(),
            compliance_level: record.compliance_level.clone(),
            zero_retention: record.zero_retention,
            allow_foreign_residency: record.allow_foreign_residency,
            compliance_overridden: record.compliance_overridden,
            override_reason_hash: sanitized.override_reason_hash.clone(),
            subject_hash: sanitized.subject_hash.clone(),
            parameters: sanitized.parameters.clone(),
            prev_hash: prev_hash.clone(),
            record_hash: record_hash.clone(),
            created_at: created_at.clone(),
        };
        let payload = stored_record.to_json();
        for sink in sinks {
            sqlx::query(
                "INSERT INTO audit_outbox (event_id, audit_seq, sink, payload) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(event_id)
            .bind(seq)
            .bind(sink)
            .bind(&payload)
            .execute(&mut **tx)
            .await?;
        }
        stored.push(stored_record);
        prev_hash = record_hash;
        seq += 1;
    }
    sqlx::query(
        "UPDATE audit_chain SET next_seq = $1, head_hash = $2, updated_at = now() WHERE id = 1",
    )
    .bind(seq)
    .bind(&prev_hash)
    .execute(&mut **tx)
    .await?;
    Ok(stored)
}

/// Appends audit records and their outbox entries inside an existing transaction.
pub async fn append_model_audit_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    records: &[NewModelAuditRecord],
    sinks: &[String],
) -> Result<Vec<ModelAuditRecord>, StoreError> {
    if records.is_empty() {
        return Ok(Vec::new());
    }
    let key = audit_key_tx(tx).await?;
    let sanitized: Vec<SanitizedRecord> = records
        .iter()
        .map(|record| sanitize_record(&key, record))
        .collect::<Result<_, _>>()?;
    let event_id = Uuid::now_v7();
    append_sanitized_tx(tx, owner, event_id, records, &sanitized, sinks, &key).await
}

impl Store {
    /// Appends a batch of model audit records and outbox entries atomically.
    pub async fn append_model_audit(
        &self,
        owner: ResourceOwner,
        records: &[NewModelAuditRecord],
        sinks: &[String],
    ) -> Result<Vec<ModelAuditRecord>, StoreError> {
        if records.is_empty() {
            return Ok(Vec::new());
        }
        let mut tx = self.pool.begin().await?;
        let stored = append_model_audit_tx(&mut tx, owner, records, sinks).await?;
        tx.commit().await?;
        Ok(stored)
    }

    /// Appends an audit batch unless the latest event for the session/job already matches.
    ///
    /// Returns the new event identifier when records were appended.
    pub async fn ensure_model_audit(
        &self,
        owner: ResourceOwner,
        session_id: Option<SessionId>,
        job_id: Option<JobId>,
        records: &[NewModelAuditRecord],
        sinks: &[String],
    ) -> Result<Option<Uuid>, StoreError> {
        if records.is_empty() {
            return Ok(None);
        }
        let mut tx = self.pool.begin().await?;
        let key = audit_key_tx(&mut tx).await?;
        let sanitized: Vec<SanitizedRecord> = records
            .iter()
            .map(|record| sanitize_record(&key, record))
            .collect::<Result<_, _>>()?;
        let latest_event: Option<Uuid> = match (session_id, job_id) {
            (Some(session_id), _) => {
                sqlx::query_scalar(
                    "SELECT event_id FROM model_audit_records \
                     WHERE tenant_id = $1 AND app_id = $2 AND session_id = $3 \
                     ORDER BY seq DESC LIMIT 1",
                )
                .bind(owner.tenant_id.0)
                .bind(owner.app_id.0)
                .bind(session_id.0)
                .fetch_optional(&mut *tx)
                .await?
            }
            (None, Some(job_id)) => {
                sqlx::query_scalar(
                    "SELECT event_id FROM model_audit_records \
                     WHERE tenant_id = $1 AND app_id = $2 AND job_id = $3 \
                     ORDER BY seq DESC LIMIT 1",
                )
                .bind(owner.tenant_id.0)
                .bind(owner.app_id.0)
                .bind(job_id.0)
                .fetch_optional(&mut *tx)
                .await?
            }
            (None, None) => None,
        };
        if let Some(event_id) = latest_event {
            let rows = sqlx::query(
                "SELECT model_id, model_version, model_checksum, purpose, \
                        compliance_level, zero_retention, allow_foreign_residency, \
                        compliance_overridden, override_reason_hash, subject_hash, \
                        parameters \
                 FROM model_audit_records WHERE event_id = $1 ORDER BY seq",
            )
            .bind(event_id)
            .fetch_all(&mut *tx)
            .await?;
            let mut existing = Vec::with_capacity(rows.len());
            for row in rows {
                let parameters: Value = row.try_get("parameters")?;
                existing.push((
                    row.try_get::<String, _>("model_id")?,
                    row.try_get::<String, _>("model_version")?,
                    row.try_get::<String, _>("model_checksum")?,
                    row.try_get::<String, _>("purpose")?,
                    row.try_get::<String, _>("compliance_level")?,
                    row.try_get::<bool, _>("zero_retention")?,
                    row.try_get::<bool, _>("allow_foreign_residency")?,
                    row.try_get::<bool, _>("compliance_overridden")?,
                    row.try_get::<Option<String>, _>("override_reason_hash")?,
                    row.try_get::<Option<String>, _>("subject_hash")?,
                    serde_json::to_string(&parameters)
                        .map_err(|error| StoreError::InvalidData(error.to_string()))?,
                ));
            }
            let mut planned: Vec<_> = records
                .iter()
                .zip(&sanitized)
                .map(|(record, sanitized)| {
                    (
                        record.model_id.clone(),
                        record.model_version.clone(),
                        record.model_checksum.clone(),
                        record.purpose.clone(),
                        record.compliance_level.clone(),
                        record.zero_retention,
                        record.allow_foreign_residency,
                        record.compliance_overridden,
                        sanitized.override_reason_hash.clone(),
                        sanitized.subject_hash.clone(),
                        sanitized.parameters_text.clone(),
                    )
                })
                .collect();
            existing.sort();
            planned.sort();
            if existing == planned {
                tx.commit().await?;
                return Ok(None);
            }
        }
        let event_id = Uuid::now_v7();
        append_sanitized_tx(&mut tx, owner, event_id, records, &sanitized, sinks, &key).await?;
        tx.commit().await?;
        Ok(Some(event_id))
    }

    /// Returns stored audit records matching the filters, newest first.
    pub async fn search_model_audit(
        &self,
        owner: Option<ResourceOwner>,
        query: &AuditQuery,
    ) -> Result<Vec<ModelAuditRecord>, StoreError> {
        let override_reason_hash = match query.override_reason.as_deref() {
            Some(reason) => {
                let key = audit_key_read_pool(&self.pool).await?;
                Some(keyed_hash(&key, reason))
            }
            None => None,
        };
        let rows = sqlx::query(
            "SELECT seq, id, event_id, tenant_id, app_id, session_id, job_id, \
                    model_id, model_version, \
                    model_checksum, purpose, compliance_level, zero_retention, \
                    allow_foreign_residency, compliance_overridden, \
                    override_reason_hash, subject_hash, parameters, prev_hash, \
                    record_hash, \
                    to_char(created_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at \
             FROM model_audit_records \
             WHERE ($1::uuid IS NULL OR tenant_id = $1) \
               AND ($2::uuid IS NULL OR app_id = $2) \
               AND ($3::uuid IS NULL OR session_id = $3) \
               AND ($4::text IS NULL OR model_id = $4) \
               AND ($5::text IS NULL OR model_checksum = $5) \
               AND ($6::bool IS NULL OR compliance_overridden = $6) \
               AND ($7::text IS NULL OR override_reason_hash = $7) \
               AND ($8::text IS NULL OR purpose = $8) \
               AND ($9::uuid IS NULL OR job_id = $9) \
               AND ($10::text IS NULL OR created_at >= $10::text::timestamptz) \
               AND ($11::text IS NULL OR created_at <= $11::text::timestamptz) \
               AND ($12::bigint IS NULL OR seq < $12) \
             ORDER BY seq DESC LIMIT $13",
        )
        .bind(
            owner
                .map(|owner| owner.tenant_id.0)
                .or(query.tenant_id.map(|id| id.0)),
        )
        .bind(
            owner
                .map(|owner| owner.app_id.0)
                .or(query.app_id.map(|id| id.0)),
        )
        .bind(query.session_id.map(|id| id.0))
        .bind(query.model_id.as_deref())
        .bind(query.model_checksum.as_deref())
        .bind(query.compliance_overridden)
        .bind(override_reason_hash.as_deref())
        .bind(query.purpose.as_deref())
        .bind(query.job_id.map(|id| id.0))
        .bind(query.after.as_deref())
        .bind(query.before.as_deref())
        .bind(query.cursor)
        .bind(query.limit.clamp(1, 1000))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(record_from_row).collect()
    }

    /// Verifies the hash chain across all retained audit records.
    pub async fn verify_model_audit_chain(&self) -> Result<AuditVerification, StoreError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
            .execute(&mut *tx)
            .await?;
        let chain = sqlx::query(
            "SELECT next_seq, head_hash, anchor_seq, anchor_hash \
             FROM audit_chain WHERE id = 1",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let rows = sqlx::query(
            "SELECT seq, id, event_id, tenant_id, app_id, session_id, job_id, \
                    model_id, model_version, model_checksum, purpose, \
                    compliance_level, zero_retention, allow_foreign_residency, \
                    compliance_overridden, override_reason_hash, subject_hash, \
                    parameters, prev_hash, record_hash, \
                    to_char(created_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at \
             FROM model_audit_records ORDER BY seq",
        )
        .fetch_all(&mut *tx)
        .await?;
        struct AuditRow {
            seq: i64,
            id: Uuid,
            event_id: Uuid,
            owner: ResourceOwner,
            record: NewModelAuditRecord,
            sanitized: SanitizedRecord,
            prev_hash: String,
            record_hash: String,
            created_at: String,
        }
        let records = rows
            .into_iter()
            .map(|row| {
                let seq: i64 = row.try_get("seq")?;
                let id: Uuid = row.try_get("id")?;
                let prev_hash: String = row.try_get("prev_hash")?;
                let record_hash: String = row.try_get("record_hash")?;
                let parameters: Value = row.try_get("parameters")?;
                let parameters_text = serde_json::to_string(&parameters)
                    .map_err(|error| StoreError::InvalidData(error.to_string()))?;
                let sanitized = SanitizedRecord {
                    override_reason_hash: row.try_get("override_reason_hash")?,
                    subject_hash: row.try_get("subject_hash")?,
                    parameters: parameters.clone(),
                    parameters_text,
                };
                let record = NewModelAuditRecord {
                    session_id: row.try_get::<Option<Uuid>, _>("session_id")?.map(SessionId),
                    job_id: row.try_get::<Option<Uuid>, _>("job_id")?.map(JobId),
                    model_id: row.try_get("model_id")?,
                    model_version: row.try_get("model_version")?,
                    model_checksum: row.try_get("model_checksum")?,
                    purpose: row.try_get("purpose")?,
                    compliance_level: row.try_get("compliance_level")?,
                    zero_retention: row.try_get("zero_retention")?,
                    allow_foreign_residency: row.try_get("allow_foreign_residency")?,
                    compliance_overridden: row.try_get("compliance_overridden")?,
                    override_reason: None,
                    subject_ref: None,
                    parameters,
                };
                let owner = ResourceOwner {
                    tenant_id: sap_domain::TenantId(row.try_get("tenant_id")?),
                    app_id: sap_domain::AppId(row.try_get("app_id")?),
                };
                Ok(AuditRow {
                    seq,
                    id,
                    event_id: row.try_get("event_id")?,
                    owner,
                    record,
                    sanitized,
                    prev_hash,
                    record_hash,
                    created_at: row.try_get("created_at")?,
                })
            })
            .collect::<Result<Vec<_>, StoreError>>()?;
        let chain_values = match &chain {
            Some(row) => Some((
                row.try_get::<i64, _>("next_seq")?,
                row.try_get::<String, _>("head_hash")?,
                row.try_get::<i64, _>("anchor_seq")?,
                row.try_get::<Option<String>, _>("anchor_hash")?,
            )),
            None => None,
        };
        if records.is_empty() {
            if let Some((next_seq, head_hash, anchor_seq, _)) = &chain_values
                && (*next_seq != 1 || *anchor_seq != 1 || head_hash.as_str() != GENESIS_HASH)
            {
                // All retained records were pruned by retention; the anchor
                // marks the next sequence and head hash.
                if !(*anchor_seq == *next_seq && *next_seq > 1) {
                    return Ok(AuditVerification {
                        records: 0,
                        head_hash: Some(head_hash.clone()),
                        broken: Some(AuditChainBreak {
                            seq: *next_seq,
                            record_id: None,
                            expected: Some(GENESIS_HASH.into()),
                            actual: Some(head_hash.clone()),
                            reason: "empty audit chain but head is not the genesis hash".into(),
                        }),
                    });
                }
            }
            return Ok(AuditVerification {
                records: 0,
                head_hash: chain_values.as_ref().map(|(_, head, _, _)| head.clone()),
                broken: None,
            });
        }
        let key = audit_key_read_tx(&mut tx).await?;
        let (anchor_seq, anchor_hash) = chain_values
            .as_ref()
            .map_or((1, None), |(_, _, seq, hash)| (*seq, hash.clone()));
        let anchored = anchor_seq > 1;
        let mut expected_seq = if anchored { anchor_seq } else { 1 };
        let mut previous_hash: Option<String> = if anchored {
            None
        } else {
            Some(GENESIS_HASH.to_owned())
        };
        let mut first = true;
        for row in &records {
            let seq = row.seq;
            if first && anchored {
                if seq != anchor_seq {
                    return Ok(AuditVerification {
                        records: records.len(),
                        head_hash: chain_values.as_ref().map(|(_, head, _, _)| head.clone()),
                        broken: Some(AuditChainBreak {
                            seq,
                            record_id: Some(row.id),
                            expected: Some(anchor_seq.to_string()),
                            actual: Some(seq.to_string()),
                            reason: "first retained audit record does not match retention anchor"
                                .into(),
                        }),
                    });
                }
                if let Some(anchor_hash) = &anchor_hash
                    && anchor_hash != &row.record_hash
                {
                    return Ok(AuditVerification {
                        records: records.len(),
                        head_hash: chain_values.as_ref().map(|(_, head, _, _)| head.clone()),
                        broken: Some(AuditChainBreak {
                            seq,
                            record_id: Some(row.id),
                            expected: Some(anchor_hash.clone()),
                            actual: Some(row.record_hash.clone()),
                            reason:
                                "first retained audit record does not match retention anchor hash"
                                    .into(),
                        }),
                    });
                }
            }
            if seq != expected_seq {
                return Ok(AuditVerification {
                    records: records.len(),
                    head_hash: chain_values.as_ref().map(|(_, head, _, _)| head.clone()),
                    broken: Some(AuditChainBreak {
                        seq: expected_seq,
                        record_id: Some(row.id),
                        expected: Some(expected_seq.to_string()),
                        actual: Some(seq.to_string()),
                        reason: "audit chain sequence gap or out-of-order link".into(),
                    }),
                });
            }
            if !(first && anchored) {
                let expected_prev = previous_hash.as_deref().unwrap_or(GENESIS_HASH);
                if row.prev_hash != expected_prev {
                    return Ok(AuditVerification {
                        records: records.len(),
                        head_hash: chain_values.as_ref().map(|(_, head, _, _)| head.clone()),
                        broken: Some(AuditChainBreak {
                            seq,
                            record_id: Some(row.id),
                            expected: Some(expected_prev.to_owned()),
                            actual: Some(row.prev_hash.clone()),
                            reason: "broken hash link: record prev_hash does not match predecessor"
                                .into(),
                        }),
                    });
                }
            }
            let canonical = canonical_record(
                seq,
                row.id,
                row.event_id,
                row.owner,
                &row.record,
                &row.sanitized,
                &row.prev_hash,
                &row.created_at,
            );
            let expected_hash = hmac_hex(&key, canonical.as_bytes());
            if expected_hash != row.record_hash {
                return Ok(AuditVerification {
                    records: records.len(),
                    head_hash: chain_values.as_ref().map(|(_, head, _, _)| head.clone()),
                    broken: Some(AuditChainBreak {
                        seq,
                        record_id: Some(row.id),
                        expected: Some(expected_hash),
                        actual: Some(row.record_hash.clone()),
                        reason: "record hash does not match stored audit content".into(),
                    }),
                });
            }
            previous_hash = Some(row.record_hash.clone());
            expected_seq = seq + 1;
            first = false;
        }
        let last_hash = previous_hash.unwrap_or_else(|| GENESIS_HASH.to_owned());
        if let Some((next_seq, head_hash, _, _)) = &chain_values
            && (*next_seq != expected_seq || *head_hash != last_hash)
        {
            return Ok(AuditVerification {
                records: records.len(),
                head_hash: Some(head_hash.clone()),
                broken: Some(AuditChainBreak {
                    seq: next_seq.saturating_sub(1),
                    record_id: None,
                    expected: Some(last_hash),
                    actual: Some(head_hash.clone()),
                    reason: "audit chain head does not match the retained tail".into(),
                }),
            });
        }
        Ok(AuditVerification {
            records: records.len(),
            head_hash: Some(last_hash),
            broken: None,
        })
    }

    /// Prunes audit records and delivered outbox rows older than `retention`.
    ///
    /// Deletion is performed with the retention guard enabled; ordinary deletes
    /// and all updates remain blocked by the append-only trigger.
    pub async fn prune_audit_records(&self, retention: Duration) -> Result<u64, StoreError> {
        let seconds = i64::try_from(retention.as_secs()).unwrap_or(i64::MAX);
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT 1 FROM audit_chain WHERE id = 1 FOR UPDATE")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL sap.audit_prune = 'on'")
            .execute(&mut *tx)
            .await?;
        let deleted = sqlx::query(
            "DELETE FROM model_audit_records \
             WHERE created_at < clock_timestamp() - ($1::bigint * interval '1 second')",
        )
        .bind(seconds)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if deleted > 0 {
            let first = sqlx::query(
                "SELECT seq, record_hash FROM model_audit_records ORDER BY seq LIMIT 1",
            )
            .fetch_optional(&mut *tx)
            .await?;
            let next_seq: i64 = sqlx::query_scalar("SELECT next_seq FROM audit_chain WHERE id = 1")
                .fetch_one(&mut *tx)
                .await?;
            let (anchor_seq, anchor_hash) = match first {
                Some(row) => (
                    row.try_get::<i64, _>("seq")?,
                    Some(row.try_get::<String, _>("record_hash")?),
                ),
                None => (next_seq, None),
            };
            sqlx::query(
                "UPDATE audit_chain \
                 SET anchor_seq = $1, anchor_hash = $2, updated_at = now() WHERE id = 1",
            )
            .bind(anchor_seq)
            .bind(anchor_hash)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "DELETE FROM audit_outbox \
             WHERE status <> 'pending' \
               AND created_at < clock_timestamp() - ($1::bigint * interval '1 second')",
        )
        .bind(seconds)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM admin_audit \
             WHERE created_at < clock_timestamp() - ($1::bigint * interval '1 second')",
        )
        .bind(seconds)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(deleted)
    }

    /// Claims due outbox deliveries, advancing their next attempt time.
    pub async fn claim_audit_outbox(
        &self,
        limit: i64,
    ) -> Result<Vec<AuditOutboxEntry>, StoreError> {
        let rows = sqlx::query(
            "WITH due AS ( \
                 SELECT id FROM audit_outbox \
                 WHERE status = 'pending' AND next_attempt_at <= now() \
                 ORDER BY id LIMIT $1 FOR UPDATE SKIP LOCKED \
             ) \
             UPDATE audit_outbox o \
             SET attempts = o.attempts + 1, \
                 next_attempt_at = now() + interval '60 seconds' \
             FROM due WHERE o.id = due.id \
             RETURNING o.id, o.event_id, o.audit_seq, o.sink, o.payload, o.attempts",
        )
        .bind(limit.clamp(1, 500))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(AuditOutboxEntry {
                    id: row.try_get("id")?,
                    event_id: row.try_get("event_id")?,
                    audit_seq: row.try_get("audit_seq")?,
                    sink: row.try_get("sink")?,
                    payload: row.try_get("payload")?,
                    attempts: row.try_get("attempts")?,
                })
            })
            .collect()
    }

    /// Records the result of an outbox delivery attempt.
    pub async fn complete_audit_outbox(
        &self,
        entry: &AuditOutboxEntry,
        delivered: bool,
        error: Option<&str>,
    ) -> Result<(), StoreError> {
        if delivered {
            sqlx::query(
                "UPDATE audit_outbox \
                 SET status = 'sent', delivered_at = now(), last_error = NULL \
                 WHERE id = $1",
            )
            .bind(entry.id)
            .execute(&self.pool)
            .await?;
            return Ok(());
        }
        let status = if entry.attempts >= MAX_OUTBOX_ATTEMPTS {
            "failed"
        } else {
            "pending"
        };
        sqlx::query(
            "UPDATE audit_outbox \
             SET status = $2, last_error = $3, \
                 next_attempt_at = CASE WHEN $2 = 'pending' \
                     THEN now() + make_interval(secs => LEAST($4::int * 5, 300)) \
                     ELSE next_attempt_at END \
             WHERE id = $1",
        )
        .bind(entry.id)
        .bind(status)
        .bind(error)
        .bind(entry.attempts)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

fn record_from_row(row: sqlx::postgres::PgRow) -> Result<ModelAuditRecord, StoreError> {
    Ok(ModelAuditRecord {
        seq: row.try_get("seq")?,
        id: row.try_get("id")?,
        event_id: row.try_get("event_id")?,
        tenant_id: TenantId(row.try_get("tenant_id")?),
        app_id: AppId(row.try_get("app_id")?),
        session_id: row.try_get::<Option<Uuid>, _>("session_id")?.map(SessionId),
        job_id: row.try_get::<Option<Uuid>, _>("job_id")?.map(JobId),
        model_id: row.try_get("model_id")?,
        model_version: row.try_get("model_version")?,
        model_checksum: row.try_get("model_checksum")?,
        purpose: row.try_get("purpose")?,
        compliance_level: row.try_get("compliance_level")?,
        zero_retention: row.try_get("zero_retention")?,
        allow_foreign_residency: row.try_get("allow_foreign_residency")?,
        compliance_overridden: row.try_get("compliance_overridden")?,
        override_reason_hash: row.try_get("override_reason_hash")?,
        subject_hash: row.try_get("subject_hash")?,
        parameters: row.try_get("parameters")?,
        prev_hash: row.try_get("prev_hash")?,
        record_hash: row.try_get("record_hash")?,
        created_at: row.try_get("created_at")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sap_domain::{AppId, TenantId};

    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();

    async fn test_store() -> (tokio::sync::MutexGuard<'static, ()>, Store) {
        let guard = LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;
        let url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
        let store = Store::connect(&url).await.unwrap();
        reset(&store).await;
        (guard, store)
    }

    async fn reset(store: &Store) {
        sqlx::query("TRUNCATE model_audit_records, audit_outbox")
            .execute(store.pool())
            .await
            .unwrap();
        sqlx::query(
            "UPDATE audit_chain SET next_seq = 1, head_hash = repeat('0', 64), \
             anchor_seq = 1, anchor_hash = NULL WHERE id = 1",
        )
        .execute(store.pool())
        .await
        .unwrap();
    }

    fn owner() -> ResourceOwner {
        ResourceOwner {
            tenant_id: TenantId::new(),
            app_id: AppId::new(),
        }
    }

    fn record(
        session: SessionId,
        model: &str,
        checksum: char,
        overridden: bool,
    ) -> NewModelAuditRecord {
        NewModelAuditRecord {
            session_id: Some(session),
            job_id: None,
            model_id: model.into(),
            model_version: "1.0.0".into(),
            model_checksum: checksum.to_string().repeat(64),
            purpose: "asr".into(),
            compliance_level: "private".into(),
            zero_retention: true,
            allow_foreign_residency: false,
            compliance_overridden: overridden,
            override_reason: Some("support case patient-name".into()),
            subject_ref: Some("patient-123".into()),
            parameters: json!({
                "language": "en",
                "hints": ["secret hint text"],
                "speaker_ids": ["patient-speaker"],
                "weight": 1.0
            }),
        }
    }

    #[tokio::test]
    async fn append_chain_verifies_sanitizes_and_writes_transactional_outbox() {
        let (_guard, store) = test_store().await;
        let owner = owner();
        let session = SessionId::new();
        let first = store
            .append_model_audit(
                owner,
                &[record(session, "qwen3-asr", 'a', true)],
                &["webhook".into()],
            )
            .await
            .unwrap();
        let second = store
            .append_model_audit(
                owner,
                &[record(session, "parakeet", 'b', false)],
                &["webhook".into(), "cloudtrail".into()],
            )
            .await
            .unwrap();
        assert_eq!(first[0].prev_hash, GENESIS_HASH);
        assert_eq!(second[0].prev_hash, first[0].record_hash);
        assert_ne!(first[0].record_hash, second[0].record_hash);

        let text = serde_json::to_string(&first[0].to_json()).unwrap();
        assert!(!text.contains("patient-123"));
        assert!(!text.contains("secret hint text"));
        assert!(!text.contains("patient-speaker"));
        assert!(!text.contains("support case patient-name"));
        assert!(text.contains("hmac-sha256:"));
        assert_eq!(first[0].parameters["language"], "en");

        let verification = store.verify_model_audit_chain().await.unwrap();
        assert!(verification.is_valid(), "{verification:?}");
        assert_eq!(verification.records, 2);

        let by_session = store
            .search_model_audit(
                Some(owner),
                &AuditQuery {
                    session_id: Some(session),
                    limit: 10,
                    ..AuditQuery::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(by_session.len(), 2);
        let by_model = store
            .search_model_audit(
                Some(owner),
                &AuditQuery {
                    model_id: Some("qwen3-asr".into()),
                    limit: 10,
                    ..AuditQuery::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(by_model.len(), 1);
        let by_checksum = store
            .search_model_audit(
                Some(owner),
                &AuditQuery {
                    model_checksum: Some("b".repeat(64)),
                    limit: 10,
                    ..AuditQuery::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(by_checksum.len(), 1);
        assert_eq!(by_checksum[0].model_id, "parakeet");
        let by_override = store
            .search_model_audit(
                Some(owner),
                &AuditQuery {
                    compliance_overridden: Some(true),
                    override_reason: Some("support case patient-name".into()),
                    limit: 10,
                    ..AuditQuery::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(by_override.len(), 1);
        assert_eq!(by_override[0].model_id, "qwen3-asr");

        let outbox_rows: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_outbox")
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(outbox_rows, 3);
        let entries = store.claim_audit_outbox(10).await.unwrap();
        assert_eq!(entries.len(), 3);
        store
            .complete_audit_outbox(&entries[0], true, None)
            .await
            .unwrap();
        store
            .complete_audit_outbox(&entries[1], false, Some("temporary"))
            .await
            .unwrap();
        let statuses: Vec<(String, String)> =
            sqlx::query_as("SELECT status, sink FROM audit_outbox ORDER BY id")
                .fetch_all(store.pool())
                .await
                .unwrap();
        assert_eq!(statuses[0].0, "sent");
        assert_eq!(statuses[1].0, "pending");
        assert_eq!(statuses[2].0, "pending");

        // The outbox write rolls back with the audit record transaction.
        let mut tx = store.pool().begin().await.unwrap();
        let before: i64 = sqlx::query_scalar("SELECT count(*) FROM model_audit_records")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        append_model_audit_tx(
            &mut tx,
            owner,
            &[record(SessionId::new(), "rolled-back", 'c', false)],
            &["webhook".into()],
        )
        .await
        .unwrap();
        tx.rollback().await.unwrap();
        let after: i64 = sqlx::query_scalar("SELECT count(*) FROM model_audit_records")
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(before, after);

        // Append-only guard rejects ordinary updates and deletes.
        assert!(
            sqlx::query("UPDATE model_audit_records SET model_id = 'tampered'")
                .execute(store.pool())
                .await
                .is_err()
        );
        assert!(
            sqlx::query("DELETE FROM model_audit_records")
                .execute(store.pool())
                .await
                .is_err()
        );
        reset(&store).await;
    }

    #[tokio::test]
    async fn read_paths_reject_missing_key_without_creating_one() {
        if std::env::var_os("SAP_AUDIT_HASH_KEY").is_some() {
            return;
        }
        let (_guard, store) = test_store().await;
        let owner = owner();
        let session = SessionId::new();
        store
            .append_model_audit(owner, &[record(session, "qwen3-asr", 'a', true)], &[])
            .await
            .unwrap();
        sqlx::query("DELETE FROM audit_hash_keys")
            .execute(store.pool())
            .await
            .unwrap();
        let verification = store.verify_model_audit_chain().await.unwrap_err();
        assert!(
            matches!(verification, StoreError::Configuration(_)),
            "{verification:?}"
        );
        let query = store
            .search_model_audit(
                Some(owner),
                &AuditQuery {
                    override_reason: Some("support case patient-name".into()),
                    limit: 10,
                    ..AuditQuery::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(query, StoreError::Configuration(_)), "{query:?}");
        let keys: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_hash_keys")
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(keys, 0, "read paths must not generate an audit key");
        reset(&store).await;
    }

    #[tokio::test]
    async fn verify_detects_broken_chain_links() {
        let (_guard, store) = test_store().await;
        let owner = owner();
        let session = SessionId::new();
        store
            .append_model_audit(
                owner,
                &[
                    record(session, "qwen3-asr", 'a', false),
                    record(session, "parakeet", 'b', false),
                ],
                &[],
            )
            .await
            .unwrap();
        let next_seq: i64 = sqlx::query_scalar("SELECT next_seq FROM audit_chain WHERE id = 1")
            .fetch_one(store.pool())
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO model_audit_records \
             (seq, id, event_id, tenant_id, app_id, model_id, model_version, \
              model_checksum, purpose, compliance_level, zero_retention, \
              allow_foreign_residency, compliance_overridden, parameters, \
              prev_hash, record_hash, created_at) \
             VALUES ($1, $2, $3, $4, $5, 'forged', '1.0.0', $6, 'asr', 'open', \
                     false, true, false, '{}'::jsonb, $7, $8, clock_timestamp())",
        )
        .bind(next_seq)
        .bind(Uuid::now_v7())
        .bind(Uuid::now_v7())
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind("d".repeat(64))
        .bind("e".repeat(64))
        .bind("f".repeat(64))
        .execute(store.pool())
        .await
        .unwrap();
        let verification = store.verify_model_audit_chain().await.unwrap();
        let broken = verification
            .broken
            .as_ref()
            .expect("forged link must be detected");
        assert_eq!(broken.seq, next_seq);
        assert!(broken.reason.contains("broken hash link"), "{broken:?}");
        assert!(!verification.is_valid());
        reset(&store).await;
    }

    #[tokio::test]
    async fn retention_prunes_records_and_keeps_chain_verifiable() {
        let (_guard, store) = test_store().await;
        let owner = owner();
        let session = SessionId::new();
        store
            .append_model_audit(owner, &[record(session, "qwen3-asr", 'a', false)], &[])
            .await
            .unwrap();
        let deleted = store.prune_audit_records(Duration::ZERO).await.unwrap();
        assert_eq!(deleted, 1);
        let verification = store.verify_model_audit_chain().await.unwrap();
        assert!(verification.is_valid(), "{verification:?}");
        assert_eq!(verification.records, 0);
        store
            .append_model_audit(owner, &[record(session, "parakeet", 'b', false)], &[])
            .await
            .unwrap();
        let verification = store.verify_model_audit_chain().await.unwrap();
        assert!(verification.is_valid(), "{verification:?}");
        assert_eq!(verification.records, 1);
        reset(&store).await;
    }

    #[tokio::test]
    async fn ensure_model_audit_skips_duplicates_and_appends_changes() {
        let (_guard, store) = test_store().await;
        let owner = owner();
        let session = SessionId::new();
        let first = record(session, "qwen3-asr", 'a', false);
        let event = store
            .ensure_model_audit(
                owner,
                Some(session),
                None,
                std::slice::from_ref(&first),
                &[],
            )
            .await
            .unwrap();
        assert!(event.is_some());
        let duplicate = store
            .ensure_model_audit(owner, Some(session), None, &[first], &[])
            .await
            .unwrap();
        assert!(duplicate.is_none());
        let changed = store
            .ensure_model_audit(
                owner,
                Some(session),
                None,
                &[record(session, "parakeet", 'b', false)],
                &[],
            )
            .await
            .unwrap();
        assert!(changed.is_some());
        let records = store
            .search_model_audit(
                Some(owner),
                &AuditQuery {
                    session_id: Some(session),
                    limit: 10,
                    ..AuditQuery::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(records.len(), 2);
        reset(&store).await;
    }
}
