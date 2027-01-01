//! Admin operations read endpoints and model lifecycle controls.

use axum::Json;
use axum::extract::{Path, Query, State};
use sap_domain::{AppId, JobId, SessionId, TenantId};
use sap_store::{
    AdminJobFilter, AdminJobModelRecord, AdminJobRecord, AdminModelEvaluationFilter,
    AdminModelEvaluationRecord, AdminModelShadowFilter, AdminModelShadowRecord,
    AdminWorkQueueRecord, AdminWorkerRecord, NewAdminModelEvaluation,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{AdminAccess, AuthCaller, Caller};
use crate::wire::{
    AdminClusterFreeSlots, AdminClusterGpu, AdminClusterModelKey, AdminClusterModelMetrics,
    AdminClusterNode, AdminClusterState, AdminJobDetail, AdminJobInfo, AdminJobList, AdminJobModel,
    AdminModelEvaluationInfo, AdminModelEvaluationList, AdminModelEvaluationMetric, AdminModelInfo,
    AdminModelLifecycleRequest, AdminModelLifecycleResult, AdminModelList, AdminModelShadowResult,
    AdminModelShadowResultList, AdminModelVersionInfo, AdminModelVersionList, AdminWorkQueue,
    AdminWorkQueueList, AdminWorkerInfo, AdminWorkerList, CreateModelEvaluation,
    CreatedModelEvaluation,
};

const DEFAULT_LIMIT: i64 = 100;

fn require_admin(caller: &Caller, access: AdminAccess) -> Result<(), ApiError> {
    caller.require_admin(access).map_err(Into::into)
}

#[allow(clippy::too_many_arguments)]
async fn audit_change(
    state: &AppState,
    caller: &Caller,
    tenant_id: Option<TenantId>,
    action: &str,
    target_type: &str,
    target_id: &str,
    before: Value,
    after: Value,
) -> Result<(), ApiError> {
    state
        .store
        .record_admin_audit(&sap_store::NewAdminAudit {
            actor_principal_id: caller.principal_id,
            actor_key_id: caller.credential_id,
            reported_actor: caller.reported_actor.clone(),
            tenant_id,
            action: action.to_owned(),
            target_type: target_type.to_owned(),
            target_id: target_id.to_owned(),
            details: json!({"before": before, "after": after}),
        })
        .await?;
    Ok(())
}

fn page_limit(limit: Option<i64>, max: i64) -> Result<usize, ApiError> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=max).contains(&limit) {
        return Err(ApiError::BadRequest(format!(
            "limit must be between 1 and {max}"
        )));
    }
    Ok(usize::try_from(limit).unwrap_or(100))
}

fn paginate<T, K: Clone>(
    mut rows: Vec<T>,
    limit: usize,
    key: impl Fn(&T) -> K,
) -> (Vec<T>, Option<K>) {
    let has_more = rows.len() > limit;
    if has_more {
        rows.truncate(limit);
    }
    let next = if has_more {
        rows.last().map(&key)
    } else {
        None
    };
    (rows, next)
}

fn validate_timestamp(value: Option<&str>, name: &str) -> Result<(), ApiError> {
    if let Some(value) = value
        && chrono::DateTime::parse_from_rfc3339(value).is_err()
    {
        return Err(ApiError::BadRequest(format!("invalid {name} timestamp")));
    }
    Ok(())
}

fn validate_text(value: &str, name: &str, max: usize) -> Result<(), ApiError> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().count() > max {
        return Err(ApiError::BadRequest(format!(
            "{name} must contain 1 to {max} characters"
        )));
    }
    Ok(())
}

fn validate_model_identifier(value: &str, name: &str) -> Result<(), ApiError> {
    validate_text(value, name, 128)?;
    let valid = value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'+'));
    if !valid {
        return Err(ApiError::BadRequest(format!(
            "{name} contains unsupported characters"
        )));
    }
    Ok(())
}

fn valid_checksum(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn to_i64(value: impl TryInto<i64>) -> i64 {
    value.try_into().unwrap_or(i64::MAX)
}

fn job_info(record: AdminJobRecord) -> AdminJobInfo {
    AdminJobInfo {
        id: record.id.0,
        tenant_id: record.tenant_id.0,
        app_id: record.app_id.0,
        session_id: record.session_id.map(|id| id.0),
        audio_id: record.audio_id,
        status: record.status,
        queue: record.queue,
        priority: i32::from(record.priority),
        error_code: record.error_code,
        created_at: record.created_at,
        updated_at: record.updated_at,
    }
}

fn job_detail(record: AdminJobRecord, models: Vec<AdminJobModelRecord>) -> AdminJobDetail {
    AdminJobDetail {
        id: record.id.0,
        tenant_id: record.tenant_id.0,
        app_id: record.app_id.0,
        session_id: record.session_id.map(|id| id.0),
        audio_id: record.audio_id,
        status: record.status,
        queue: record.queue,
        priority: i32::from(record.priority),
        error_code: record.error_code,
        created_at: record.created_at,
        updated_at: record.updated_at,
        models: models
            .into_iter()
            .map(|model| AdminJobModel {
                model_id: model.model_id,
                model_version: model.model_version,
                checksum: model.checksum,
                purpose: model.purpose,
            })
            .collect(),
    }
}

fn queue_info(record: AdminWorkQueueRecord) -> AdminWorkQueue {
    AdminWorkQueue {
        queue: record.queue,
        pending: record.pending,
        leased: record.leased,
        succeeded: record.succeeded,
        failed: record.failed,
        oldest_pending_at: record.oldest_pending_at,
    }
}

fn worker_info(record: AdminWorkerRecord) -> AdminWorkerInfo {
    AdminWorkerInfo {
        worker_id: record.worker_id,
        active_leases: record.active_leases,
        queues: record.queues,
        kinds: record.kinds,
        oldest_lease_expires_at: record.oldest_lease_expires_at,
    }
}

fn evaluation_info(record: AdminModelEvaluationRecord) -> AdminModelEvaluationInfo {
    let metrics = serde_json::from_value::<Vec<AdminModelEvaluationMetric>>(record.metrics)
        .unwrap_or_default();
    AdminModelEvaluationInfo {
        id: record.id,
        model_id: record.model_id,
        model_version: record.model_version,
        checksum: record.checksum,
        golden_version: record.golden_version,
        golden_commit: record.golden_commit,
        split: record.split,
        candidate_system: record.candidate_system,
        current_system: record.current_system,
        passed: record.passed,
        missing_items: i64::from(record.missing_items),
        failed_metrics: i64::from(record.failed_metrics),
        metrics,
        created_at: record.created_at,
    }
}

fn shadow_info(record: AdminModelShadowRecord) -> AdminModelShadowResult {
    AdminModelShadowResult {
        id: record.id,
        model_id: record.model_id,
        model_version: record.model_version,
        checksum: record.checksum,
        session_id: record.session_id.map(|id| id.0),
        job_id: record.job_id.map(|id| id.0),
        outcome: record.outcome,
        error_code: record.error_code,
        latency_ms: record.latency_ms,
        utterances: record.utterances,
        created_at: record.created_at,
    }
}

fn model_key(key: &sap_cluster::ModelKey) -> AdminClusterModelKey {
    AdminClusterModelKey {
        model_id: key.id.clone(),
        model_version: key.version.clone(),
    }
}

// Jobs.

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct AdminJobsQuery {
    #[serde(default)]
    tenant_id: Option<Uuid>,
    #[serde(default)]
    app_id: Option<Uuid>,
    #[serde(default)]
    session_id: Option<Uuid>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    queue: Option<String>,
    #[serde(default)]
    model_id: Option<String>,
    #[serde(default)]
    cursor: Option<Uuid>,
    #[serde(default)]
    limit: Option<i64>,
}

#[utoipa::path(
    get,
    path = "/v1/admin/jobs",
    operation_id = "listAdminJobs",
    tag = "admin",
    summary = "List jobs without transcript content or raw errors",
    params(AdminJobsQuery),
    responses((status = 200, description = "Successful response", body = AdminJobList))
)]
pub(crate) async fn list_admin_jobs(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<AdminJobsQuery>,
) -> Result<Json<AdminJobList>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    let limit = page_limit(query.limit, 200)?;
    let rows = state
        .store
        .list_admin_jobs(&AdminJobFilter {
            tenant_id: query.tenant_id.map(TenantId),
            app_id: query.app_id.map(AppId),
            session_id: query.session_id.map(SessionId),
            status: query.status,
            queue: query.queue,
            model_id: query.model_id,
            cursor: query.cursor.map(JobId),
            limit: limit as i64,
        })
        .await?;
    let (rows, next_cursor) = paginate(rows, limit, |record| record.id.0);
    Ok(Json(AdminJobList {
        jobs: rows.into_iter().map(job_info).collect(),
        next_cursor,
    }))
}

#[utoipa::path(
    get,
    path = "/v1/admin/jobs/{job_id}",
    operation_id = "getAdminJob",
    tag = "admin",
    summary = "Read one job with models used but no tenant content",
    params(("job_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = AdminJobDetail))
)]
pub(crate) async fn get_admin_job(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(job_id): Path<Uuid>,
) -> Result<Json<AdminJobDetail>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    let record = state
        .store
        .get_admin_job(JobId(job_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("job not found".into()))?;
    let models = state.store.list_admin_job_models(JobId(job_id)).await?;
    Ok(Json(job_detail(record, models)))
}

// Queues and workers.

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct AdminScopeQuery {
    #[serde(default)]
    tenant_id: Option<Uuid>,
    #[serde(default)]
    app_id: Option<Uuid>,
}

#[utoipa::path(
    get,
    path = "/v1/admin/queues",
    operation_id = "listAdminWorkQueues",
    tag = "admin",
    summary = "Summarize work queues by status",
    params(AdminScopeQuery),
    responses((status = 200, description = "Successful response", body = AdminWorkQueueList))
)]
pub(crate) async fn list_admin_work_queues(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<AdminScopeQuery>,
) -> Result<Json<AdminWorkQueueList>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    let rows = state
        .store
        .list_admin_work_queues(query.tenant_id.map(TenantId), query.app_id.map(AppId))
        .await?;
    Ok(Json(AdminWorkQueueList {
        queues: rows.into_iter().map(queue_info).collect(),
    }))
}

#[utoipa::path(
    get,
    path = "/v1/admin/workers",
    operation_id = "listAdminWorkers",
    tag = "admin",
    summary = "List worker identities holding active leases",
    params(AdminScopeQuery),
    responses((status = 200, description = "Successful response", body = AdminWorkerList))
)]
pub(crate) async fn list_admin_workers(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<AdminScopeQuery>,
) -> Result<Json<AdminWorkerList>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    let rows = state
        .store
        .list_admin_workers(query.tenant_id.map(TenantId), query.app_id.map(AppId))
        .await?;
    Ok(Json(AdminWorkerList {
        workers: rows.into_iter().map(worker_info).collect(),
    }))
}

// Models and versions.

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct AdminModelsQuery {
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
}

fn admin_model_info(
    model_id: String,
    versions: &[sap_store::ModelVersionRecord],
    configured: &[sap_processing::ModelManifest],
) -> AdminModelInfo {
    let model_versions: Vec<_> = versions
        .iter()
        .filter(|version| version.model_id == model_id)
        .collect();
    let active = model_versions.iter().find(|version| version.active);
    let manifest = configured.iter().find(|manifest| manifest.id == model_id);
    let binding = manifest.map(sap_processing::ModelBinding::from);
    AdminModelInfo {
        model_id,
        active_version: active.map(|version| version.version.clone()),
        active_checksum: active.map(|version| version.checksum.clone()),
        spdx: binding.as_ref().map(|binding| binding.spdx.clone()),
        commercial_use: binding.as_ref().map(|binding| {
            match binding.commercial_use {
                sap_processing::CommercialUse::Allowed => "allowed",
                sap_processing::CommercialUse::NotAllowed => "not_allowed",
            }
            .to_owned()
        }),
        backend: binding
            .as_ref()
            .map(|binding| binding.backend.as_str().to_owned()),
        compliance_level: binding
            .as_ref()
            .map(|binding| binding.compliance.level.as_str().to_owned()),
        versions: to_i64(model_versions.len()),
    }
}

#[utoipa::path(
    get,
    path = "/v1/admin/models",
    operation_id = "listAdminModels",
    tag = "admin",
    summary = "List configured and stored models",
    params(AdminModelsQuery),
    responses((status = 200, description = "Successful response", body = AdminModelList))
)]
pub(crate) async fn list_admin_models(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<AdminModelsQuery>,
) -> Result<Json<AdminModelList>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    let limit = page_limit(query.limit, 200)?;
    let versions = state.store.list_model_versions(None).await?;
    let mut model_ids: std::collections::BTreeSet<String> = versions
        .iter()
        .map(|version| version.model_id.clone())
        .collect();
    let configured = match state.pipeline.as_ref() {
        Some(runtime) => runtime.manifests().await,
        None => Vec::new(),
    };
    for manifest in &configured {
        model_ids.insert(manifest.id.clone());
    }
    let mut models = Vec::new();
    for model_id in model_ids {
        if query
            .cursor
            .as_deref()
            .is_some_and(|cursor| model_id.as_str() <= cursor)
        {
            continue;
        }
        models.push(admin_model_info(model_id, &versions, &configured));
    }
    let (models, next_cursor) = paginate(models, limit, |model| model.model_id.clone());
    Ok(Json(AdminModelList {
        models,
        next_cursor,
    }))
}

#[utoipa::path(
    get,
    path = "/v1/admin/models/{model_id}",
    operation_id = "getAdminModel",
    tag = "admin",
    summary = "Read one configured or stored model",
    params(("model_id" = String, Path)),
    responses((status = 200, description = "Successful response", body = AdminModelInfo))
)]
pub(crate) async fn get_admin_model(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(model_id): Path<String>,
) -> Result<Json<AdminModelInfo>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    if model_id.trim().is_empty() || model_id.chars().count() > 128 {
        return Err(ApiError::BadRequest("invalid model id".into()));
    }
    let versions = state.store.list_model_versions(Some(&model_id)).await?;
    let configured = match state.pipeline.as_ref() {
        Some(runtime) => runtime.manifests().await,
        None => Vec::new(),
    };
    if versions.is_empty() && !configured.iter().any(|manifest| manifest.id == model_id) {
        return Err(ApiError::NotFound("model not found".into()));
    }
    Ok(Json(admin_model_info(model_id, &versions, &configured)))
}

#[utoipa::path(
    get,
    path = "/v1/admin/models/{model_id}/versions",
    operation_id = "listAdminModelVersions",
    tag = "admin",
    summary = "List stored versions for one model",
    params(("model_id" = String, Path)),
    responses((status = 200, description = "Successful response", body = AdminModelVersionList))
)]
pub(crate) async fn list_admin_model_versions(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(model_id): Path<String>,
) -> Result<Json<AdminModelVersionList>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    if model_id.trim().is_empty() || model_id.chars().count() > 128 {
        return Err(ApiError::BadRequest("invalid model id".into()));
    }
    let versions = state.store.list_model_versions(Some(&model_id)).await?;
    let versions = versions
        .into_iter()
        .map(|version| AdminModelVersionInfo {
            model_id: version.model_id,
            model_version: version.version,
            checksum: version.checksum,
            active: version.active,
            activated_at: version.activated_at,
            retired_at: version.retired_at,
        })
        .collect();
    Ok(Json(AdminModelVersionList { versions }))
}

// Model evaluation results and gate.

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct AdminModelEvaluationsQuery {
    #[serde(default)]
    model_id: Option<String>,
    #[serde(default)]
    model_version: Option<String>,
    #[serde(default)]
    after: Option<String>,
    #[serde(default)]
    before: Option<String>,
    #[serde(default)]
    cursor: Option<Uuid>,
    #[serde(default)]
    limit: Option<i64>,
}

#[utoipa::path(
    get,
    path = "/v1/admin/model-evaluations",
    operation_id = "listAdminModelEvaluations",
    tag = "admin",
    summary = "List model evaluation gate results",
    params(AdminModelEvaluationsQuery),
    responses((status = 200, description = "Successful response", body = AdminModelEvaluationList))
)]
pub(crate) async fn list_admin_model_evaluations(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<AdminModelEvaluationsQuery>,
) -> Result<Json<AdminModelEvaluationList>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    let limit = page_limit(query.limit, 200)?;
    validate_timestamp(query.after.as_deref(), "after")?;
    validate_timestamp(query.before.as_deref(), "before")?;
    let rows = state
        .store
        .list_admin_model_evaluations(&AdminModelEvaluationFilter {
            model_id: query.model_id,
            model_version: query.model_version,
            after: query.after,
            before: query.before,
            cursor: query.cursor,
            limit: limit as i64,
        })
        .await?;
    let (rows, next_cursor) = paginate(rows, limit, |row| row.id);
    Ok(Json(AdminModelEvaluationList {
        evaluations: rows.into_iter().map(evaluation_info).collect(),
        next_cursor,
    }))
}

#[utoipa::path(
    post,
    path = "/v1/admin/model-evaluations",
    operation_id = "recordAdminModelEvaluation",
    tag = "admin",
    summary = "Record a model evaluation gate result",
    request_body = CreateModelEvaluation,
    responses((status = 200, description = "Successful response", body = CreatedModelEvaluation))
)]
pub(crate) async fn record_admin_model_evaluation(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Json(request): Json<CreateModelEvaluation>,
) -> Result<Json<CreatedModelEvaluation>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsWrite)?;
    validate_model_identifier(&request.model_id, "model_id")?;
    validate_model_identifier(&request.model_version, "model_version")?;
    if !valid_checksum(&request.checksum) {
        return Err(ApiError::BadRequest(
            "checksum must be a 64-character hexadecimal SHA-256".into(),
        ));
    }
    for (value, name) in [
        (&request.golden_version, "golden_version"),
        (&request.golden_commit, "golden_commit"),
        (&request.split, "split"),
        (&request.candidate_system, "candidate_system"),
        (&request.current_system, "current_system"),
    ] {
        validate_text(value, name, 200)?;
    }
    if request.missing_items < 0 {
        return Err(ApiError::BadRequest(
            "missing_items must not be negative".into(),
        ));
    }
    let missing_items = i32::try_from(request.missing_items)
        .map_err(|_| ApiError::BadRequest("missing_items is too large".into()))?;
    for metric in &request.metrics {
        validate_text(&metric.slot, "metric slot", 100)?;
        if metric.candidate.is_some_and(|value| !value.is_finite())
            || metric.current.is_some_and(|value| !value.is_finite())
        {
            return Err(ApiError::BadRequest("metric values must be finite".into()));
        }
    }
    let failed_metrics = i32::try_from(
        request
            .metrics
            .iter()
            .filter(|metric| !metric.passed)
            .count(),
    )
    .map_err(|_| ApiError::BadRequest("too many metrics".into()))?;
    let metrics = serde_json::to_value(&request.metrics)
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let id = state
        .store
        .record_admin_model_evaluation(&NewAdminModelEvaluation {
            model_id: request.model_id.clone(),
            model_version: request.model_version.clone(),
            checksum: request.checksum.clone(),
            golden_version: request.golden_version,
            golden_commit: request.golden_commit,
            split: request.split,
            candidate_system: request.candidate_system,
            current_system: request.current_system,
            passed: request.passed,
            missing_items,
            failed_metrics,
            metrics,
        })
        .await?;
    audit_change(
        &state,
        &caller,
        None,
        "model.evaluation.record",
        "model_evaluation",
        &id.to_string(),
        Value::Null,
        json!({
            "id": id,
            "model_id": request.model_id,
            "model_version": request.model_version,
            "checksum": request.checksum,
            "passed": request.passed,
        }),
    )
    .await?;
    Ok(Json(CreatedModelEvaluation { id }))
}

// Model shadow results.

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct AdminModelShadowsQuery {
    #[serde(default)]
    model_id: Option<String>,
    #[serde(default)]
    model_version: Option<String>,
    #[serde(default)]
    session_id: Option<Uuid>,
    #[serde(default)]
    job_id: Option<Uuid>,
    #[serde(default)]
    outcome: Option<String>,
    #[serde(default)]
    after: Option<String>,
    #[serde(default)]
    before: Option<String>,
    #[serde(default)]
    cursor: Option<Uuid>,
    #[serde(default)]
    limit: Option<i64>,
}

#[utoipa::path(
    get,
    path = "/v1/admin/model-shadows",
    operation_id = "listAdminModelShadows",
    tag = "admin",
    summary = "List model shadow evaluation results",
    params(AdminModelShadowsQuery),
    responses((status = 200, description = "Successful response", body = AdminModelShadowResultList))
)]
pub(crate) async fn list_admin_model_shadows(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<AdminModelShadowsQuery>,
) -> Result<Json<AdminModelShadowResultList>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    let limit = page_limit(query.limit, 200)?;
    validate_timestamp(query.after.as_deref(), "after")?;
    validate_timestamp(query.before.as_deref(), "before")?;
    if let Some(outcome) = &query.outcome
        && !matches!(outcome.as_str(), "succeeded" | "failed")
    {
        return Err(ApiError::BadRequest(
            "outcome must be succeeded or failed".into(),
        ));
    }
    let rows = state
        .store
        .list_admin_model_shadows(&AdminModelShadowFilter {
            model_id: query.model_id,
            model_version: query.model_version,
            session_id: query.session_id.map(SessionId),
            job_id: query.job_id.map(JobId),
            outcome: query.outcome,
            after: query.after,
            before: query.before,
            cursor: query.cursor,
            limit: limit as i64,
        })
        .await?;
    let (rows, next_cursor) = paginate(rows, limit, |row| row.id);
    Ok(Json(AdminModelShadowResultList {
        results: rows.into_iter().map(shadow_info).collect(),
        next_cursor,
    }))
}

// Model promotion and rollback.

#[utoipa::path(
    post,
    path = "/v1/admin/models/{model_id}/promote",
    operation_id = "promoteAdminModel",
    tag = "admin",
    summary = "Promote a validated model manifest after its evaluation gate passes",
    params(("model_id" = String, Path)),
    request_body = AdminModelLifecycleRequest,
    responses((status = 200, description = "Successful response", body = AdminModelLifecycleResult))
)]
pub(crate) async fn promote_admin_model(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(model_id): Path<String>,
    Json(request): Json<AdminModelLifecycleRequest>,
) -> Result<Json<AdminModelLifecycleResult>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsWrite)?;
    let manifest = sap_processing::ModelManifest::parse(&request.manifest)
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    if manifest.id != model_id {
        return Err(ApiError::BadRequest(
            "manifest id does not match the promoted model".into(),
        ));
    }
    let checksum = manifest.binding().checksum;
    let runtime = state
        .pipeline
        .as_ref()
        .ok_or_else(|| ApiError::Conflict("model pipeline is not configured".into()))?;
    runtime
        .validate_manifest(&manifest)
        .await
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let evaluation = state
        .store
        .latest_admin_model_evaluation(&manifest.id, &manifest.version, &checksum)
        .await?
        .ok_or_else(|| {
            ApiError::Conflict("model evaluation gate has not passed for this version".into())
        })?;
    if !evaluation.passed {
        return Err(ApiError::Conflict(
            "latest model evaluation gate result for this version did not pass".into(),
        ));
    }
    let before = state
        .store
        .list_model_versions(Some(&model_id))
        .await?
        .into_iter()
        .find(|version| version.active);
    let manifest_dir = runtime
        .manifest_dir_for(&model_id)
        .ok_or_else(|| ApiError::Conflict("no model manifest directory configured".into()))?;
    let outcome =
        crate::model_lifecycle::promote_manifest(&state.store, &request.manifest, &manifest_dir)
            .await
            .map_err(map_lifecycle_error)?;
    let before_value = before.as_ref().map_or_else(
        || json!({"model_id": model_id, "active": false}),
        |version| {
            json!({
                "model_id": version.model_id,
                "model_version": version.version,
                "checksum": version.checksum,
                "active": true,
            })
        },
    );
    let after_value = json!({
        "model_id": outcome.promotion.active.model_id,
        "model_version": outcome.promotion.active.version,
        "checksum": outcome.promotion.active.checksum,
        "active": true,
    });
    audit_change(
        &state,
        &caller,
        None,
        "model.promote",
        "model",
        &model_id,
        before_value,
        after_value,
    )
    .await?;
    Ok(Json(lifecycle_result(outcome.promotion)))
}

#[utoipa::path(
    post,
    path = "/v1/admin/models/{model_id}/rollback",
    operation_id = "rollbackAdminModel",
    tag = "admin",
    summary = "Roll a model back to its most recently retired version",
    params(("model_id" = String, Path)),
    responses((status = 200, description = "Successful response", body = AdminModelLifecycleResult))
)]
pub(crate) async fn rollback_admin_model(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(model_id): Path<String>,
) -> Result<Json<AdminModelLifecycleResult>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsWrite)?;
    let runtime = state
        .pipeline
        .as_ref()
        .ok_or_else(|| ApiError::Conflict("model pipeline is not configured".into()))?;
    let manifest_dir = runtime
        .manifest_dir_for(&model_id)
        .ok_or_else(|| ApiError::Conflict("no model manifest directory configured".into()))?;
    let before = state
        .store
        .list_model_versions(Some(&model_id))
        .await?
        .into_iter()
        .find(|version| version.active)
        .ok_or_else(|| ApiError::NotFound("model has no active version".into()))?;
    let outcome = crate::model_lifecycle::rollback(&state.store, &model_id, &manifest_dir)
        .await
        .map_err(map_lifecycle_error)?;
    let after_value = json!({
        "model_id": outcome.promotion.active.model_id,
        "model_version": outcome.promotion.active.version,
        "checksum": outcome.promotion.active.checksum,
        "active": true,
    });
    audit_change(
        &state,
        &caller,
        None,
        "model.rollback",
        "model",
        &model_id,
        json!({
            "model_id": before.model_id,
            "model_version": before.version,
            "checksum": before.checksum,
            "active": true,
        }),
        after_value,
    )
    .await?;
    Ok(Json(lifecycle_result(outcome.promotion)))
}

fn lifecycle_result(promotion: sap_store::ModelPromotion) -> AdminModelLifecycleResult {
    AdminModelLifecycleResult {
        model_id: promotion.active.model_id,
        active_version: promotion.active.version,
        active_checksum: promotion.active.checksum,
        retired_version: promotion
            .retired
            .as_ref()
            .map(|version| version.version.clone()),
        retired_checksum: promotion.retired.map(|version| version.checksum),
    }
}

fn map_lifecycle_error(message: String) -> ApiError {
    let lower = message.to_ascii_lowercase();
    if lower.starts_with("conflict:")
        || lower.contains("immutable")
        || lower.contains("no retired version")
    {
        ApiError::Conflict(message)
    } else if lower.starts_with("resource not found:")
        || lower.starts_with("not found:")
        || lower.contains("has no active version")
    {
        ApiError::NotFound(message)
    } else if lower.contains("database error") {
        ApiError::Internal(message)
    } else {
        ApiError::BadRequest(message)
    }
}

// Cluster state.

#[utoipa::path(
    get,
    path = "/v1/admin/cluster",
    operation_id = "getAdminClusterState",
    tag = "admin",
    summary = "Read cluster nodes, hardware, placement and model metrics",
    responses((status = 200, description = "Successful response", body = AdminClusterState))
)]
pub(crate) async fn get_admin_cluster_state(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
) -> Result<Json<AdminClusterState>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    let Some(handle) = state.cluster.as_ref() else {
        return Ok(Json(AdminClusterState {
            enabled: false,
            local_node: None,
            nodes: Vec::new(),
            unplaced_models: Vec::new(),
            models: Vec::new(),
        }));
    };
    let now_ms = sap_cluster::unix_ms();
    let cluster_state = handle.state();
    let mut nodes = Vec::new();
    for node in cluster_state.known_nodes() {
        let Some(advertisement) = cluster_state.advertisement(&node, now_ms) else {
            continue;
        };
        nodes.push(AdminClusterNode {
            node_id: node.as_str().to_owned(),
            healthy: cluster_state.is_healthy(&node, now_ms),
            draining: advertisement.draining,
            zone: advertisement.zone.clone(),
            cpu_cores: i64::from(advertisement.hardware.cpu_cores),
            memory_mb: to_i64(advertisement.hardware.memory_mb),
            gpus: advertisement
                .hardware
                .gpus
                .iter()
                .map(|gpu| AdminClusterGpu {
                    name: gpu.name.clone(),
                    memory_mb: to_i64(gpu.memory_mb),
                })
                .collect(),
            active_requests: i64::from(advertisement.load.active_requests),
            queued_requests: i64::from(advertisement.load.queued_requests),
            loaded_models: advertisement.loaded_models.iter().map(model_key).collect(),
        });
    }
    let unplaced_models = handle
        .placement()
        .unplaced_models()
        .iter()
        .map(model_key)
        .collect();
    let metrics = handle.metrics();
    let models = metrics
        .models
        .iter()
        .map(|(key, metrics)| AdminClusterModelMetrics {
            model_id: key.id.clone(),
            model_version: key.version.clone(),
            copies: to_i64(metrics.copies),
            loaded_copies: to_i64(metrics.loaded_copies),
            refused_work: to_i64(metrics.refused_work),
            moves: to_i64(metrics.moves),
            free_slots: metrics
                .free_slots
                .iter()
                .map(|(kind, free)| AdminClusterFreeSlots {
                    kind: kind.as_str().to_owned(),
                    free: i64::from(*free),
                })
                .collect(),
        })
        .collect();
    Ok(Json(AdminClusterState {
        enabled: true,
        local_node: Some(cluster_state.local_node().as_str().to_owned()),
        nodes,
        unplaced_models,
        models,
    }))
}
