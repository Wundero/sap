//! Model audit record planning, lookup, and transactional outbox sinks.

use std::time::Duration;

use axum::Json;
use axum::extract::{Query, State};
use hmac::{Hmac, KeyInit, Mac};
use sap_domain::{InventedTextRemovals, JobId, ResourceOwner, SessionId};
use sap_processing::{ComplianceRequirements, ModelBinding, ModelCompliance, ValidatedPipeline};
use sap_store::{AuditQuery, ModelAuditRecord, NewModelAuditRecord, Store, StoreError};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use url::Url;
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{Action, AuthCaller};
use crate::config::AuditSinkConfig;
use crate::model_pipeline::ModelPipelineRuntime;

type HmacSha256 = Hmac<Sha256>;

const LEGACY_ASR_MODEL: &str = "legacy-http-asr";
const LEGACY_EMBEDDER_MODEL: &str = "legacy-http-embedder";

fn synthetic_checksum(model_id: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(model_id.as_bytes());
    let bytes = digest.finalize();
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(text, "{byte:02x}");
    }
    text
}

fn policy_compliance(policy: &Value) -> (bool, Option<String>) {
    let Some(compliance) = policy.get("compliance") else {
        return (false, None);
    };
    let overridden = compliance
        .get("overridden")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let reason = compliance
        .get("reason")
        .and_then(Value::as_str)
        .map(str::to_owned);
    (overridden, reason)
}

fn base_inference_parameters(policy: &Value) -> Map<String, Value> {
    let mut parameters = Map::new();
    for key in [
        "language",
        "min_speakers",
        "max_speakers",
        "speaker_match_threshold",
        "draft_hints",
        "speaker_ids",
        "hints",
        "stream_id",
        "channel_index",
        "filter_invented_text",
        "settings_version",
    ] {
        if let Some(value) = policy.get(key)
            && !value.is_null()
        {
            parameters.insert(key.to_owned(), value.clone());
        }
    }
    parameters
}

#[allow(clippy::too_many_arguments)]
fn record_for_binding(
    binding: &ModelBinding,
    purpose: &str,
    weight: Option<f32>,
    window_ms: Option<u64>,
    requirements: &ComplianceRequirements,
    policy: &Value,
    subject_ref: &Option<String>,
    session_id: Option<SessionId>,
    job_id: Option<JobId>,
) -> NewModelAuditRecord {
    let (compliance_overridden, override_reason) = policy_compliance(policy);
    let mut parameters = base_inference_parameters(policy);
    if let Some(weight) = weight {
        let weight = weight
            .to_string()
            .parse::<f64>()
            .unwrap_or_else(|_| f64::from(weight));
        parameters.insert("weight".into(), json!(weight));
    }
    if let Some(window_ms) = window_ms {
        parameters.insert("window_ms".into(), json!(window_ms));
    }
    if let Some(precision) = &binding.precision {
        parameters.insert("precision".into(), json!(precision));
    }
    NewModelAuditRecord {
        session_id,
        job_id,
        model_id: binding.id.clone(),
        model_version: binding.version.clone(),
        model_checksum: binding.checksum.clone(),
        purpose: purpose.to_owned(),
        compliance_level: requirements.level.as_str().to_owned(),
        zero_retention: requirements.zero_retention,
        allow_foreign_residency: requirements.allow_foreign_residency,
        compliance_overridden,
        override_reason,
        subject_ref: subject_ref.clone(),
        parameters: Value::Object(parameters),
    }
}

/// Returns a policy copy with the effective invented-text filter flag.
#[must_use]
pub(crate) fn policy_with_filter_flag(policy: &Value, enabled: bool) -> Value {
    let mut policy = policy.clone();
    if let Some(object) = policy.as_object_mut() {
        object.insert("filter_invented_text".into(), json!(enabled));
    }
    policy
}

/// Copies ASR audit records with effective filter flag and invented-text removal counts.
///
/// Only ASR records receive removal counts; reasons and counts are added without
/// transcript text.
#[must_use]
pub(crate) fn with_invented_text_removals(
    records: &[NewModelAuditRecord],
    removals: InventedTextRemovals,
    filter_enabled: bool,
) -> Vec<NewModelAuditRecord> {
    let mut reasons = Vec::new();
    if removals.prompt_echo > 0 {
        reasons.push("prompt_echo");
    }
    if removals.subtitle_credit > 0 {
        reasons.push("subtitle_credit");
    }
    records
        .iter()
        .cloned()
        .map(|mut record| {
            if record.purpose != "asr" {
                return record;
            }
            let mut parameters =
                match std::mem::replace(&mut record.parameters, Value::Object(Map::new())) {
                    Value::Object(map) => map,
                    _ => Map::new(),
                };
            parameters.insert("filter_invented_text".into(), json!(filter_enabled));
            if !removals.is_empty() {
                parameters.insert(
                    "invented_text_removed".into(),
                    json!({
                        "prompt_echo": removals.prompt_echo,
                        "subtitle_credit": removals.subtitle_credit,
                        "reasons": reasons,
                    }),
                );
            }
            record.parameters = Value::Object(parameters);
            record
        })
        .collect()
}

/// Builds audit records for every model in a validated pipeline snapshot.
#[allow(clippy::too_many_arguments)]
pub(crate) fn records_for_bindings(
    bindings: &ValidatedPipeline,
    window_ms: Option<u64>,
    requirements: &ComplianceRequirements,
    policy: &Value,
    subject_ref: &Option<String>,
    session_id: Option<SessionId>,
    job_id: Option<JobId>,
) -> Vec<NewModelAuditRecord> {
    let mut records = Vec::new();
    for slot in &bindings.asr {
        records.push(record_for_binding(
            &slot.model,
            "asr",
            Some(slot.weight),
            window_ms,
            requirements,
            policy,
            subject_ref,
            session_id,
            job_id,
        ));
    }
    for alignment in &bindings.alignment {
        records.push(record_for_binding(
            &alignment.model,
            "alignment",
            None,
            None,
            requirements,
            policy,
            subject_ref,
            session_id,
            job_id,
        ));
    }
    if let Some(diarization) = &bindings.diarization {
        if let Some(model) = &diarization.model {
            records.push(record_for_binding(
                &model.model,
                "diarization",
                None,
                None,
                requirements,
                policy,
                subject_ref,
                session_id,
                job_id,
            ));
        }
        for (purpose, substage) in [
            ("segmentation", &diarization.segmentation),
            ("speaker_embedding", &diarization.speaker_embedding),
            ("clustering", &diarization.clustering),
        ] {
            if let Some(substage) = substage {
                records.push(record_for_binding(
                    &substage.model,
                    purpose,
                    None,
                    None,
                    requirements,
                    policy,
                    subject_ref,
                    session_id,
                    job_id,
                ));
            }
        }
    }
    for slot in &bindings.shadow {
        records.push(record_for_binding(
            &slot.model,
            "shadow",
            Some(slot.weight),
            None,
            requirements,
            policy,
            subject_ref,
            session_id,
            job_id,
        ));
    }
    records
}

fn legacy_record(
    model_id: &str,
    purpose: &str,
    requirements: &ComplianceRequirements,
    policy: &Value,
    subject_ref: &Option<String>,
    session_id: Option<SessionId>,
    job_id: Option<JobId>,
) -> NewModelAuditRecord {
    let (compliance_overridden, override_reason) = policy_compliance(policy);
    NewModelAuditRecord {
        session_id,
        job_id,
        model_id: model_id.to_owned(),
        model_version: "unversioned".into(),
        model_checksum: synthetic_checksum(model_id),
        purpose: purpose.into(),
        compliance_level: requirements.level.as_str().to_owned(),
        zero_retention: requirements.zero_retention,
        allow_foreign_residency: requirements.allow_foreign_residency,
        compliance_overridden,
        override_reason,
        subject_ref: subject_ref.clone(),
        parameters: Value::Object(base_inference_parameters(policy)),
    }
}

/// Builds audit records for a pipeline snapshot plus the independent legacy embedder.
#[allow(clippy::too_many_arguments)]
pub(crate) fn pipeline_audit_records(
    bindings: &ValidatedPipeline,
    window_ms: Option<u64>,
    embedder_configured: bool,
    requirements: &ComplianceRequirements,
    policy: &Value,
    subject_ref: &Option<String>,
    session_id: Option<SessionId>,
    job_id: Option<JobId>,
) -> Vec<NewModelAuditRecord> {
    let mut records = records_for_bindings(
        bindings,
        window_ms,
        requirements,
        policy,
        subject_ref,
        session_id,
        job_id,
    );
    if embedder_configured {
        records.push(legacy_record(
            LEGACY_EMBEDDER_MODEL,
            "embeddings",
            requirements,
            policy,
            subject_ref,
            session_id,
            job_id,
        ));
    }
    records
}

/// Plans audit records for the active pipeline or legacy HTTP backends.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn plan_model_audit(
    pipeline: Option<&ModelPipelineRuntime>,
    legacy_asr: Option<&ModelCompliance>,
    embedder: Option<&ModelCompliance>,
    requirements: &ComplianceRequirements,
    policy: &Value,
    subject_ref: &Option<String>,
    session_id: Option<SessionId>,
    job_id: Option<JobId>,
) -> Result<Vec<NewModelAuditRecord>, ApiError> {
    if let Some(runtime) = pipeline {
        let built = runtime
            .pipeline_for(requirements)
            .await
            .map_err(|error| ApiError::Unavailable(format!("compliance policy: {error}")))?;
        return Ok(pipeline_audit_records(
            &built.bindings,
            Some(runtime.window_ms()),
            embedder.is_some(),
            requirements,
            policy,
            subject_ref,
            session_id,
            job_id,
        ));
    }
    let mut records = Vec::new();
    if legacy_asr.is_some() || embedder.is_none() {
        records.push(legacy_record(
            LEGACY_ASR_MODEL,
            "asr",
            requirements,
            policy,
            subject_ref,
            session_id,
            job_id,
        ));
    }
    if embedder.is_some() {
        records.push(legacy_record(
            LEGACY_EMBEDDER_MODEL,
            "embeddings",
            requirements,
            policy,
            subject_ref,
            session_id,
            job_id,
        ));
    }
    Ok(records)
}

/// Plans audit records for a session using server state.
pub(crate) async fn plan_session_audit(
    state: &AppState,
    requirements: &ComplianceRequirements,
    policy: &Value,
    subject_ref: Option<String>,
    session_id: Option<SessionId>,
    job_id: Option<JobId>,
) -> Result<Vec<NewModelAuditRecord>, ApiError> {
    let filter_invented_text = state.effective_filter_invented_text().await;
    let policy = policy_with_filter_flag(policy, filter_invented_text);
    plan_model_audit(
        state.pipeline.as_deref(),
        state.compliance.legacy_asr.as_ref(),
        state.compliance.embedder.as_ref(),
        requirements,
        &policy,
        &subject_ref,
        session_id,
        job_id,
    )
    .await
}

/// Appends planned audit records for a session outside an existing transaction.
pub(crate) async fn append_session_audit(
    state: &AppState,
    owner: ResourceOwner,
    records: &[NewModelAuditRecord],
) -> Result<Vec<ModelAuditRecord>, ApiError> {
    let sinks = state.audit.sink_names();
    state
        .store
        .append_model_audit(owner, records, &sinks)
        .await
        .map_err(ApiError::from)
}

/// Ensures the latest audit event matches the active models, appending on change.
pub(crate) async fn ensure_audit_current(
    state: &AppState,
    owner: ResourceOwner,
    session_id: Option<SessionId>,
    job_id: Option<JobId>,
    records: &[NewModelAuditRecord],
) -> Result<Option<Uuid>, ApiError> {
    let sinks = state.audit.sink_names();
    state
        .store
        .ensure_model_audit(owner, session_id, job_id, records, &sinks)
        .await
        .map_err(ApiError::from)
}

#[derive(Debug, Deserialize, Default, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ListAuditQuery {
    #[serde(default)]
    session_id: Option<Uuid>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    checksum: Option<String>,
    #[serde(default, rename = "override")]
    override_filter: Option<bool>,
    #[serde(default)]
    override_reason: Option<String>,
    #[serde(default)]
    purpose: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
}

/// Lists model audit records for the caller's app with lookup filters.
#[utoipa::path(
    get,
    path = "/v1/audit-records",
    operation_id = "listAuditRecords",
    tag = "audit",
    summary = "List model audit records",
    params(ListAuditQuery),
    responses((status = 200, description = "Successful response", body = crate::wire::ModelAuditRecordList))
)]
pub(crate) async fn list_audit_records(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<ListAuditQuery>,
) -> Result<Json<Value>, ApiError> {
    caller.require(Action::JobsRead)?;
    let owner = caller.owner()?;
    let records = state
        .store
        .search_model_audit(
            Some(owner),
            &AuditQuery {
                session_id: query.session_id.map(SessionId),
                model_id: query.model,
                model_checksum: query.checksum,
                compliance_overridden: query.override_filter,
                override_reason: query.override_reason,
                purpose: query.purpose,
                limit: query.limit.unwrap_or(100),
                ..AuditQuery::default()
            },
        )
        .await?;
    Ok(Json(json!({
        "records": records.iter().map(ModelAuditRecord::to_json).collect::<Vec<_>>()
    })))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut text = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(text, "{byte:02x}");
    }
    text
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(text, "{byte:02x}");
    }
    text
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

struct AwsCredentials {
    access_key_id: String,
    secret_access_key: String,
    session_token: Option<String>,
}

fn resolve_aws_credentials(
    access_key_id: Option<&str>,
    secret_access_key: Option<&str>,
    session_token: Option<&str>,
) -> Result<AwsCredentials, String> {
    let access_key_id = access_key_id
        .map(str::to_owned)
        .or_else(|| std::env::var("AWS_ACCESS_KEY_ID").ok())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "AWS access key id is not configured for CloudTrail Lake sink".to_owned())?;
    let secret_access_key = secret_access_key
        .map(str::to_owned)
        .or_else(|| std::env::var("AWS_SECRET_ACCESS_KEY").ok())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            "AWS secret access key is not configured for CloudTrail Lake sink".to_owned()
        })?;
    let session_token = session_token
        .map(str::to_owned)
        .or_else(|| std::env::var("AWS_SESSION_TOKEN").ok())
        .filter(|value| !value.is_empty());
    Ok(AwsCredentials {
        access_key_id,
        secret_access_key,
        session_token,
    })
}

/// Builds AWS SigV4 authorization headers for a request.
#[allow(clippy::too_many_arguments)]
fn sigv4_headers(
    method: &str,
    host: &str,
    path: &str,
    service: &str,
    region: &str,
    body: &[u8],
    credentials: &AwsCredentials,
    timestamp: &str,
) -> Vec<(String, String)> {
    let date = &timestamp[..8];
    let payload_hash = sha256_hex(body);
    let mut headers = vec![
        ("content-type".to_owned(), "application/json".to_owned()),
        ("host".to_owned(), host.to_owned()),
        ("x-amz-date".to_owned(), timestamp.to_owned()),
    ];
    if let Some(token) = &credentials.session_token {
        headers.push(("x-amz-security-token".to_owned(), token.clone()));
    }
    headers.sort_by(|left, right| left.0.cmp(&right.0));
    let canonical_headers: String = headers
        .iter()
        .map(|(name, value)| format!("{name}:{}\n", value.trim()))
        .collect();
    let signed_headers = headers
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let canonical_request =
        format!("{method}\n{path}\n\n{canonical_headers}\n{signed_headers}\n{payload_hash}");
    let scope = format!("{date}/{region}/{service}/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{timestamp}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );
    let mut key = hmac_sha256(
        format!("AWS4{}", credentials.secret_access_key).as_bytes(),
        date.as_bytes(),
    );
    key = hmac_sha256(&key, region.as_bytes());
    key = hmac_sha256(&key, service.as_bytes());
    key = hmac_sha256(&key, b"aws4_request");
    let signature = encode_hex(&hmac_sha256(&key, string_to_sign.as_bytes()));
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
        credentials.access_key_id
    );
    let mut output: Vec<(String, String)> = headers
        .into_iter()
        .filter(|(name, _)| name != "host")
        .collect();
    output.push(("authorization".to_owned(), authorization));
    output
}

#[allow(clippy::too_many_arguments)]
async fn deliver_cloudtrail_lake(
    endpoint: &str,
    region: &str,
    channel_arn: &str,
    external_id: &str,
    access_key_id: Option<&str>,
    secret_access_key: Option<&str>,
    session_token: Option<&str>,
    payload: &Value,
) -> Result<(), String> {
    let credentials = resolve_aws_credentials(access_key_id, secret_access_key, session_token)?;
    let base = Url::parse(endpoint).map_err(|error| format!("invalid endpoint: {error}"))?;
    let host = base
        .host_str()
        .ok_or_else(|| "audit sink endpoint has no host".to_owned())?;
    let host_header = base
        .port()
        .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}"));
    let path = if base.path().is_empty() || base.path() == "/" {
        "/PutAuditEvents"
    } else {
        base.path()
    };
    let event_id = payload
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let event_data = serde_json::to_string(payload)
        .map_err(|error| format!("serialize audit payload: {error}"))?;
    let body = json!({
        "channelArn": channel_arn,
        "externalId": external_id,
        "auditEvents": [{
            "eventData": event_data,
            "id": event_id,
        }],
    });
    let body_bytes =
        serde_json::to_vec(&body).map_err(|error| format!("serialize request: {error}"))?;
    let timestamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let signed = sigv4_headers(
        "POST",
        &host_header,
        path,
        "cloudtrail-data",
        region,
        &body_bytes,
        &credentials,
        &timestamp,
    );
    let url = format!("{}://{host_header}{path}", base.scheme());
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| error.to_string())?;
    let mut request = client.post(url).body(body_bytes);
    for (name, value) in signed {
        request = request.header(name, value);
    }
    let response = request.send().await.map_err(|error| error.to_string())?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("CloudTrail Lake returned HTTP {status}: {text}"));
    }
    if let Ok(value) = serde_json::from_str::<Value>(&text)
        && value
            .get("failedAuditEventIds")
            .and_then(Value::as_array)
            .is_some_and(|failed| !failed.is_empty())
    {
        return Err(format!("CloudTrail Lake rejected audit event: {text}"));
    }
    Ok(())
}

async fn deliver_webhook(
    url: &str,
    bearer_token: Option<&str>,
    payload: &Value,
) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| error.to_string())?;
    let mut request = client.post(url).json(payload);
    if let Some(token) = bearer_token {
        request = request.bearer_auth(token);
    }
    let response = request.send().await.map_err(|error| error.to_string())?;
    let status = response.status();
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        return Err(format!("audit webhook returned HTTP {status}: {text}"));
    }
    Ok(())
}

async fn deliver_sink(sink: &AuditSinkConfig, payload: &Value) -> Result<(), String> {
    match sink {
        AuditSinkConfig::CloudtrailLake {
            endpoint,
            region,
            channel_arn,
            external_id,
            access_key_id,
            secret_access_key,
            session_token,
            ..
        } => {
            deliver_cloudtrail_lake(
                endpoint,
                region,
                channel_arn,
                external_id.as_str(),
                access_key_id.as_deref(),
                secret_access_key.as_deref(),
                session_token.as_deref(),
                payload,
            )
            .await
        }
        AuditSinkConfig::Webhook {
            url, bearer_token, ..
        } => deliver_webhook(url, bearer_token.as_deref(), payload).await,
    }
}

/// Delivers one batch of due outbox rows to configured sinks.
pub async fn dispatch_audit_outbox_once(
    store: &Store,
    sinks: &[AuditSinkConfig],
) -> Result<usize, StoreError> {
    let entries = store.claim_audit_outbox(50).await?;
    let mut delivered = 0;
    for entry in &entries {
        let result = match sinks.iter().find(|sink| sink.name() == entry.sink) {
            Some(sink) => deliver_sink(sink, &entry.payload).await,
            None => Err(format!("audit sink '{}' is not configured", entry.sink)),
        };
        match result {
            Ok(()) => {
                store.complete_audit_outbox(entry, true, None).await?;
                delivered += 1;
            }
            Err(error) => {
                tracing::warn!(
                    sink = %entry.sink,
                    outbox_id = entry.id,
                    %error,
                    "audit outbox delivery failed"
                );
                store
                    .complete_audit_outbox(entry, false, Some(&error))
                    .await?;
            }
        }
    }
    Ok(delivered)
}

/// Runs the periodic transactional-outbox dispatcher.
pub async fn run_audit_outbox_worker(store: Store, sinks: Vec<AuditSinkConfig>) {
    loop {
        match dispatch_audit_outbox_once(&store, &sinks).await {
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "audit outbox dispatch failed"),
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Runs periodic audit retention pruning.
pub async fn run_audit_retention(
    store: Store,
    fallback_retention_seconds: u64,
    settings: crate::settings::SettingsRuntime,
) {
    loop {
        let retention_seconds = settings
            .audit_retention_seconds(fallback_retention_seconds)
            .await;
        if retention_seconds > 0 {
            let retention = Duration::from_secs(retention_seconds);
            match store.prune_audit_records(retention).await {
                Ok(deleted) if deleted > 0 => {
                    tracing::info!(deleted, "pruned expired model audit records");
                }
                Ok(_) => {}
                Err(error) => tracing::warn!(%error, "model audit retention failed"),
            }
        }
        tokio::time::sleep(Duration::from_secs(3600)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sap_processing::{
        BackendRegistry, ComplianceLevel, CompliancePolicy, ModelManifest, ModelRegistry,
        PipelineSpec, ValidatedPipeline,
    };

    fn manifest_toml(id: &str, stages: &str, level: &str) -> String {
        format!(
            r#"
schema = 1
id = "{id}"
version = "1.0.0"
backend = "sidecar"
protocol = "onnx_asr"

[capabilities]
stages = [{stages}]

[license]
spdx = "Apache-2.0"
commercial_use = "allowed"

[compliance]
level = "{level}"
zero_retention = true
foreign_residency = false

[weights]
uri = "s3://models/{id}/v1.bin"
sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
"#
        )
    }

    #[test]
    fn shadow_models_are_included_in_audit_records_with_effective_parameters() {
        let directory =
            std::env::temp_dir().join(format!("sap-audit-plan-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&directory).unwrap();
        let asr_path = directory.join("asr.toml");
        let shadow_path = directory.join("shadow.toml");
        std::fs::write(&asr_path, manifest_toml("asr", "\"asr\"", "private")).unwrap();
        std::fs::write(
            &shadow_path,
            manifest_toml("shadow-asr", "\"asr\"", "private"),
        )
        .unwrap();
        let registry =
            ModelRegistry::load_paths(&[asr_path, shadow_path], CompliancePolicy::default())
                .unwrap();
        let backends = BackendRegistry::with_sidecar();
        let spec: PipelineSpec = toml::from_str(
            r#"
asr = [{ model = "asr", weight = 0.8, url = "http://127.0.0.1:9" }]
shadow = [{ model = "shadow-asr", weight = 0.5, url = "http://127.0.0.1:10" }]
"#,
        )
        .unwrap();
        let pipeline = ValidatedPipeline::from_spec(&spec, &registry, &backends).unwrap();
        let requirements = ComplianceRequirements::for_level(ComplianceLevel::Private);
        let policy = json!({
            "compliance": {
                "level": "private",
                "zero_retention": true,
                "allow_foreign_residency": false,
                "overridden": true,
                "reason": "support-case"
            },
            "language": "en",
            "draft_hints": true,
            "hints": ["sensitive hint"]
        });
        let session = SessionId::new();
        let records = records_for_bindings(
            &pipeline,
            Some(30_000),
            &requirements,
            &policy,
            &Some("patient-ref".into()),
            Some(session),
            None,
        );
        let purposes: Vec<_> = records
            .iter()
            .map(|record| record.purpose.as_str())
            .collect();
        assert_eq!(purposes, vec!["asr", "shadow"]);
        let asr = &records[0];
        assert_eq!(asr.model_id, "asr");
        assert_eq!(asr.model_version, "1.0.0");
        assert_eq!(asr.model_checksum, "a".repeat(64));
        assert_eq!(asr.compliance_level, "private");
        assert!(asr.compliance_overridden);
        assert_eq!(asr.override_reason.as_deref(), Some("support-case"));
        assert_eq!(asr.subject_ref.as_deref(), Some("patient-ref"));
        assert_eq!(asr.parameters["language"], "en");
        assert_eq!(asr.parameters["window_ms"], 30_000);
        assert_eq!(asr.parameters["weight"], 0.8);
        assert_eq!(asr.parameters["hints"][0], "sensitive hint");
        let shadow = &records[1];
        assert_eq!(shadow.model_id, "shadow-asr");
        assert_eq!(shadow.parameters["weight"], 0.5);
        let with_embedder = pipeline_audit_records(
            &pipeline,
            Some(30_000),
            true,
            &requirements,
            &policy,
            &None,
            Some(session),
            None,
        );
        let purposes: Vec<_> = with_embedder
            .iter()
            .map(|record| record.purpose.as_str())
            .collect();
        assert_eq!(purposes, vec!["asr", "shadow", "embeddings"]);
        assert_eq!(with_embedder[2].model_id, "legacy-http-embedder");
        let _ = std::fs::remove_dir_all(directory);
    }

    struct AnyStageFactory;

    #[async_trait::async_trait]
    impl sap_processing::BackendFactory for AnyStageFactory {
        fn kind(&self) -> sap_processing::BackendKind {
            sap_processing::BackendKind::Native
        }

        fn validate_stage(
            &self,
            _binding: &sap_processing::ModelBinding,
            _stage: sap_processing::StageKind,
            _url: Option<&str>,
        ) -> Result<(), sap_processing::ModelError> {
            Ok(())
        }
    }

    #[test]
    fn tinyasr_native_manifest_has_local_compliance_and_audit_entry() {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../config/tinyasr-model.example.toml");
        let registry = ModelRegistry::load_paths(&[manifest], CompliancePolicy::default()).unwrap();
        let backends = crate::backends::registry();
        let spec: PipelineSpec = toml::from_str("asr = [{ model = \"tinyasr\" }]").unwrap();
        let pipeline = ValidatedPipeline::from_spec(&spec, &registry, &backends).unwrap();
        let binding = &pipeline.asr[0].model;
        assert_eq!(binding.backend, sap_processing::BackendKind::Native);
        assert_eq!(binding.architecture.as_deref(), Some("tinyasr"));
        assert_eq!(binding.spdx, "Apache-2.0");
        assert_eq!(binding.compliance.level, ComplianceLevel::Local);
        assert!(binding.compliance.zero_retention);
        assert!(!binding.compliance.foreign_residency);
        let requirements = ComplianceRequirements::for_level(ComplianceLevel::Local);
        let records = records_for_bindings(
            &pipeline,
            Some(30_000),
            &requirements,
            &json!({"language": "uz-Cyrl"}),
            &None,
            None,
            None,
        );
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].model_id, "tinyasr");
        assert_eq!(records[0].purpose, "asr");
        assert_eq!(records[0].compliance_level, "local");
        assert_eq!(records[0].parameters["language"], "uz-Cyrl");
        assert_eq!(records[0].parameters["window_ms"], 30_000);
    }

    #[test]
    fn alignment_models_are_included_in_audit_records_with_checksum() {
        let directory =
            std::env::temp_dir().join(format!("sap-audit-align-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&directory).unwrap();
        let asr_path = directory.join("asr.toml");
        let aligner_path = directory.join("aligner.toml");
        let aligner_es_path = directory.join("aligner-es.toml");
        std::fs::write(&asr_path, manifest_toml("asr", "\"asr\"", "private")).unwrap();
        std::fs::write(
            &aligner_path,
            manifest_toml("aligner-en", "\"alignment\"", "private")
                .replace("backend = \"sidecar\"", "backend = \"native\""),
        )
        .unwrap();
        std::fs::write(
            &aligner_es_path,
            manifest_toml("aligner-es", "\"alignment\"", "private")
                .replace("backend = \"sidecar\"", "backend = \"native\""),
        )
        .unwrap();
        let registry = ModelRegistry::load_paths(
            &[asr_path, aligner_path, aligner_es_path],
            CompliancePolicy::default(),
        )
        .unwrap();
        let mut backends = BackendRegistry::with_sidecar();
        backends.register(std::sync::Arc::new(AnyStageFactory));
        let spec: PipelineSpec = toml::from_str(
            r#"
asr = [{ model = "asr", weight = 1.0, url = "http://127.0.0.1:9" }]

[[alignment]]
model = "aligner-en"

[[alignment]]
model = "aligner-es"
"#,
        )
        .unwrap();
        let pipeline = ValidatedPipeline::from_spec(&spec, &registry, &backends).unwrap();
        let requirements = ComplianceRequirements::for_level(ComplianceLevel::Private);
        let records = records_for_bindings(
            &pipeline,
            Some(30_000),
            &requirements,
            &json!({"align_words": true}),
            &None,
            None,
            None,
        );
        let purposes: Vec<_> = records
            .iter()
            .map(|record| record.purpose.as_str())
            .collect();
        assert_eq!(purposes, vec!["asr", "alignment", "alignment"]);
        assert_eq!(records[1].model_id, "aligner-en");
        assert_eq!(records[2].model_id, "aligner-es");
        assert_eq!(
            records[1].model_checksum,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn sigv4_headers_include_authorization_and_session_token() {
        let credentials = AwsCredentials {
            access_key_id: "AKIDEXAMPLE".into(),
            secret_access_key: "secret".into(),
            session_token: Some("token".into()),
        };
        let headers = sigv4_headers(
            "POST",
            "cloudtrail-data.us-east-1.amazonaws.com",
            "/PutAuditEvents",
            "cloudtrail-data",
            "us-east-1",
            b"{}",
            &credentials,
            "20261226T120000Z",
        );
        let names: Vec<_> = headers.iter().map(|(name, _)| name.as_str()).collect();
        assert!(names.contains(&"authorization"));
        assert!(names.contains(&"x-amz-security-token"));
        let authorization = headers
            .iter()
            .find(|(name, _)| name == "authorization")
            .unwrap();
        assert!(
            authorization
                .1
                .contains("Credential=AKIDEXAMPLE/20261226/us-east-1/cloudtrail-data/aws4_request")
        );
        assert!(authorization.1.contains("SignedHeaders="));
    }
    #[test]
    fn invented_text_removals_scope_to_asr_and_record_filter_flag() {
        let record = |purpose: &str| NewModelAuditRecord {
            session_id: None,
            job_id: None,
            model_id: purpose.into(),
            model_version: "1.0.0".into(),
            model_checksum: "a".repeat(64),
            purpose: purpose.into(),
            compliance_level: "open".into(),
            zero_retention: false,
            allow_foreign_residency: false,
            compliance_overridden: false,
            override_reason: None,
            subject_ref: None,
            parameters: json!({"language": "en"}),
        };
        let records = vec![record("asr"), record("alignment")];
        let updated = with_invented_text_removals(
            &records,
            InventedTextRemovals {
                prompt_echo: 2,
                subtitle_credit: 1,
            },
            true,
        );
        let removed = &updated[0].parameters["invented_text_removed"];
        assert_eq!(removed["prompt_echo"], 2);
        assert_eq!(removed["subtitle_credit"], 1);
        assert_eq!(
            removed["reasons"],
            json!(["prompt_echo", "subtitle_credit"])
        );
        assert_eq!(updated[0].parameters["filter_invented_text"], true);
        assert_eq!(updated[0].parameters["language"], "en");
        assert!(!updated[0].parameters.to_string().contains("alpha"));
        assert!(updated[1].parameters.get("invented_text_removed").is_none());
        assert!(updated[1].parameters.get("filter_invented_text").is_none());

        let disabled =
            with_invented_text_removals(&[record("asr")], InventedTextRemovals::default(), false);
        assert_eq!(disabled[0].parameters["filter_invented_text"], false);
        assert!(
            disabled[0]
                .parameters
                .get("invented_text_removed")
                .is_none()
        );

        let flagged_policy = policy_with_filter_flag(&json!({"language": "en"}), false);
        let parameters = base_inference_parameters(&flagged_policy);
        assert_eq!(parameters["filter_invented_text"], false);
        assert_eq!(
            base_inference_parameters(&json!({"language": "en"})).get("filter_invented_text"),
            None
        );
    }

    #[test]
    fn audit_records_include_exact_precision_for_transcribe_cpp_models() {
        let manifest = ModelManifest::parse(
            r#"
schema = 1
id = "qwen3-asr"
version = "1.7.0"
precision = "q4_k_m"
gpu_memory_mb = 8192
backend = "transcribe_cpp"

[capabilities]
stages = ["asr"]

[license]
spdx = "Apache-2.0"
commercial_use = "allowed"

[weights]
uri = "s3://models/qwen3-asr.gguf"
sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
"#,
        )
        .unwrap();
        let registry =
            ModelRegistry::from_manifests(vec![manifest], CompliancePolicy::default()).unwrap();
        let spec: PipelineSpec = toml::from_str("asr = [{ model = \"qwen3-asr\" }]").unwrap();
        let backends = crate::backends::registry();
        let pipeline = ValidatedPipeline::from_spec(&spec, &registry, &backends).unwrap();
        let requirements = ComplianceRequirements::for_level(ComplianceLevel::Private);
        let records = records_for_bindings(
            &pipeline,
            Some(30_000),
            &requirements,
            &json!({"language": "en"}),
            &None,
            None,
            None,
        );
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].model_id, "qwen3-asr");
        assert_eq!(records[0].model_version, "1.7.0");
        assert_eq!(records[0].parameters["precision"], "q4_k_m");
    }
}
