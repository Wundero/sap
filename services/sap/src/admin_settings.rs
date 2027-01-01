//! Admin runtime settings versions, previews, exports, status, and tenant overrides.

use std::collections::{BTreeMap, BTreeSet};

use axum::Json;
use axum::extract::{Path, Query, State};
use sap_domain::TenantId;
use sap_processing::ComplianceLevel;
use sap_store::{NewAdminAudit, NewSettingsVersion, TenantSettingOverrideRecord};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{AdminAccess, AuthCaller, Caller};
use crate::settings::{DangerousChange, ValidationOutcome, export_toml, require_dangerous_allowed};
use crate::wire::{
    AdminSettingsAlert, AdminSettingsCurrent, AdminSettingsExport, AdminSettingsHistory,
    AdminSettingsNodeStatus, AdminSettingsPreviewRequest, AdminSettingsRestoreRequest,
    AdminSettingsSaveRequest, AdminSettingsSaved, AdminSettingsStatus, AdminSettingsVersion,
    AdminTenantSettings, AdminTenantSettingsRequest, DeletedResource,
};

const DEFAULT_LIMIT: i64 = 100;
const SPEND_RESET_PERIODS: &[&str] = &["daily", "weekly", "monthly", "yearly"];
const RETENTION_KEYS: &[&str] = &[
    "recordings",
    "conversations",
    "speech_requests",
    "speaker_samples",
    "usage_detail",
    "usage_rollup",
];

fn require_admin(caller: &Caller, access: AdminAccess) -> Result<(), ApiError> {
    caller.require_admin(access).map_err(Into::into)
}

fn author(caller: &Caller) -> String {
    caller
        .reported_actor
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| {
            caller.credential_id.map_or_else(
                || format!("principal:{}", caller.principal_id.0),
                |id| format!("key:{id}"),
            )
        })
}

#[allow(clippy::too_many_arguments)]
async fn audit(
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
        .record_admin_audit(&NewAdminAudit {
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

fn version_info(record: sap_store::SettingsVersionRecord) -> AdminSettingsVersion {
    AdminSettingsVersion {
        version: record.version,
        after: record.settings,
        before: record.before,
        author: record.author,
        reason: record.reason,
        validation: record.validation,
        restored_from: record.restored_from,
        created_at: record.created_at,
    }
}

fn validation_value(outcome: &ValidationOutcome) -> Value {
    serde_json::to_value(outcome).unwrap_or_else(|_| json!({"valid": outcome.valid}))
}

async fn current_settings(state: &AppState) -> Result<(i64, Value), ApiError> {
    state.settings.ensure_initialized(state).await;
    let latest = state.store.latest_settings_version().await?;
    if let Some(latest) = latest {
        return Ok((latest.version, latest.settings));
    }
    let base = state.settings.base().await.unwrap_or_default();
    Ok((0, base))
}

async fn audit_settings_version(
    state: &AppState,
    caller: &Caller,
    action: &str,
    version: &sap_store::SettingsVersionRecord,
    dangerous: DangerousChange,
) -> Result<(), ApiError> {
    let changed_keys: Vec<String> = outcome_changed_keys(&version.before, &version.settings);
    audit(
        state,
        caller,
        None,
        action,
        "settings",
        &version.version.to_string(),
        json!({
            "version": if version.version > 1 { Some(version.version - 1) } else { None },
            "settings_version": version.version - 1,
        }),
        json!({
            "version": version.version,
            "settings_version": version.version,
            "restored_from": version.restored_from,
            "reason": version.reason,
            "changed_keys": changed_keys,
            "dangerous": dangerous.any(),
            "loosens_compliance": dangerous.loosens_compliance,
            "shortens_audit_retention": dangerous.shortens_audit_retention,
        }),
    )
    .await
}

fn outcome_changed_keys(before: &Value, after: &Value) -> Vec<String> {
    let mut keys = BTreeSet::new();
    if let (Some(before), Some(after)) = (before.as_object(), after.as_object()) {
        for key in before.keys().chain(after.keys()) {
            if before.get(key) != after.get(key) {
                keys.insert(key.clone());
            }
        }
    }
    keys.into_iter().collect()
}

#[utoipa::path(
    get,
    path = "/v1/admin/settings",
    operation_id = "getSettings",
    tag = "admin",
    summary = "Get current effective runtime settings",
    responses((status = 200, description = "Successful response", body = AdminSettingsCurrent))
)]
pub(crate) async fn get_settings(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
) -> Result<Json<AdminSettingsCurrent>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    let (version, settings) = current_settings(&state).await?;
    let locked = state.settings.locked().await;
    Ok(Json(AdminSettingsCurrent {
        version,
        settings,
        locked,
    }))
}

#[utoipa::path(
    post,
    path = "/v1/admin/settings/preview",
    operation_id = "previewSettings",
    tag = "admin",
    summary = "Preview and validate a runtime settings change",
    request_body = AdminSettingsPreviewRequest,
    responses((status = 200, description = "Successful response", body = ValidationOutcome))
)]
pub(crate) async fn preview_settings(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Json(request): Json<AdminSettingsPreviewRequest>,
) -> Result<Json<ValidationOutcome>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    state.settings.ensure_initialized(&state).await;
    let (_, current) = current_settings(&state).await?;
    let base = state.settings.base().await.unwrap_or_default();
    match state
        .settings
        .merge_patch(&current, &request.settings)
        .await
    {
        Ok(candidate) => {
            let outcome = state
                .settings
                .validate_document(&state.store, &candidate, &current, &base)
                .await;
            Ok(Json(outcome))
        }
        Err(errors) => Ok(Json(ValidationOutcome {
            valid: false,
            errors,
            warnings: Vec::new(),
            changes: Vec::new(),
            dangerous: DangerousChange::default(),
        })),
    }
}

#[utoipa::path(
    post,
    path = "/v1/admin/settings",
    operation_id = "saveSettings",
    tag = "admin",
    summary = "Validate, save, and apply a new runtime settings version",
    request_body = AdminSettingsSaveRequest,
    responses((status = 200, description = "Successful response", body = AdminSettingsSaved))
)]
pub(crate) async fn save_settings(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Json(request): Json<AdminSettingsSaveRequest>,
) -> Result<Json<AdminSettingsSaved>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsWrite)?;
    state.settings.ensure_initialized(&state).await;
    let (current_version, current) = current_settings(&state).await?;
    if request.expected_version != current_version {
        return Err(ApiError::Conflict(format!(
            "settings version conflict: expected {}, current is {current_version}",
            request.expected_version
        )));
    }
    if request.reason.trim().is_empty() {
        return Err(ApiError::BadRequest(
            "a non-empty reason is required for settings changes".into(),
        ));
    }
    let base = state.settings.base().await.unwrap_or_default();
    let candidate = state
        .settings
        .merge_patch(&current, &request.settings)
        .await
        .map_err(|errors| {
            if errors.iter().any(|error| error.contains("locked")) {
                ApiError::Conflict(errors.join("; "))
            } else {
                ApiError::BadRequest(errors.join("; "))
            }
        })?;
    let outcome = state
        .settings
        .validate_document(&state.store, &candidate, &current, &base)
        .await;
    if !outcome.valid {
        return Err(ApiError::BadRequest(outcome.errors.join("; ")));
    }
    require_dangerous_allowed(&outcome, &request.reason, &caller)?;
    let saved = state
        .store
        .create_settings_version(&NewSettingsVersion {
            expected_version: current_version,
            settings: candidate,
            before: current,
            author: author(&caller),
            reason: request.reason.trim().to_owned(),
            validation: validation_value(&outcome),
            restored_from: None,
        })
        .await?;
    audit_settings_version(
        &state,
        &caller,
        "settings.update",
        &saved,
        outcome.dangerous,
    )
    .await?;
    let apply_result = state
        .settings
        .apply_or_alert(&state.store, saved.version, saved.settings.clone())
        .await;
    Ok(Json(AdminSettingsSaved {
        version: saved.version,
        settings: saved.settings,
        validation: saved.validation,
        applied: apply_result.is_ok(),
        apply_error: apply_result.err(),
    }))
}

#[utoipa::path(
    post,
    path = "/v1/admin/settings/restore/{version}",
    operation_id = "restoreSettings",
    tag = "admin",
    summary = "Restore a previous runtime settings version as a new version",
    params(("version" = i64, Path)),
    request_body = AdminSettingsRestoreRequest,
    responses((status = 200, description = "Successful response", body = AdminSettingsSaved))
)]
pub(crate) async fn restore_settings(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(version): Path<i64>,
    Json(request): Json<AdminSettingsRestoreRequest>,
) -> Result<Json<AdminSettingsSaved>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsWrite)?;
    state.settings.ensure_initialized(&state).await;
    let (current_version, current) = current_settings(&state).await?;
    if request.expected_version != current_version {
        return Err(ApiError::Conflict(format!(
            "settings version conflict: expected {}, current is {current_version}",
            request.expected_version
        )));
    }
    if request.reason.trim().is_empty() {
        return Err(ApiError::BadRequest(
            "a non-empty reason is required for settings changes".into(),
        ));
    }
    let old = state
        .store
        .get_settings_version(version)
        .await?
        .ok_or_else(|| ApiError::NotFound("settings version not found".into()))?;
    let base = state.settings.base().await.unwrap_or_default();
    let candidate = state
        .settings
        .merge_patch(&old.settings, &json!({}))
        .await
        .map_err(|errors| ApiError::BadRequest(errors.join("; ")))?;
    let outcome = state
        .settings
        .validate_document(&state.store, &candidate, &current, &base)
        .await;
    if !outcome.valid {
        return Err(ApiError::BadRequest(outcome.errors.join("; ")));
    }
    require_dangerous_allowed(&outcome, &request.reason, &caller)?;
    let saved = state
        .store
        .create_settings_version(&NewSettingsVersion {
            expected_version: current_version,
            settings: candidate,
            before: current,
            author: author(&caller),
            reason: request.reason.trim().to_owned(),
            validation: validation_value(&outcome),
            restored_from: Some(old.version),
        })
        .await?;
    audit_settings_version(
        &state,
        &caller,
        "settings.restore",
        &saved,
        outcome.dangerous,
    )
    .await?;
    let apply_result = state
        .settings
        .apply_or_alert(&state.store, saved.version, saved.settings.clone())
        .await;
    Ok(Json(AdminSettingsSaved {
        version: saved.version,
        settings: saved.settings,
        validation: saved.validation,
        applied: apply_result.is_ok(),
        apply_error: apply_result.err(),
    }))
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct SettingsHistoryQuery {
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    before: Option<i64>,
}

#[utoipa::path(
    get,
    path = "/v1/admin/settings/history",
    operation_id = "listSettingsHistory",
    tag = "admin",
    summary = "List immutable runtime settings versions",
    params(SettingsHistoryQuery),
    responses((status = 200, description = "Successful response", body = AdminSettingsHistory))
)]
pub(crate) async fn list_settings_history(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<SettingsHistoryQuery>,
) -> Result<Json<AdminSettingsHistory>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=200).contains(&limit) {
        return Err(ApiError::BadRequest(
            "limit must be between 1 and 200".into(),
        ));
    }
    let mut rows = state
        .store
        .list_settings_versions(limit, query.before)
        .await?;
    let limit = usize::try_from(limit).unwrap_or(100);
    let has_more = rows.len() > limit;
    if has_more {
        rows.truncate(limit);
    }
    let next_cursor = if has_more {
        rows.last().map(|row| row.version)
    } else {
        None
    };
    Ok(Json(AdminSettingsHistory {
        versions: rows.into_iter().map(version_info).collect(),
        next_cursor,
    }))
}

#[utoipa::path(
    get,
    path = "/v1/admin/settings/history/{version}",
    operation_id = "getSettingsVersion",
    tag = "admin",
    summary = "Get one runtime settings version",
    params(("version" = i64, Path)),
    responses((status = 200, description = "Successful response", body = AdminSettingsVersion))
)]
pub(crate) async fn get_settings_version(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(version): Path<i64>,
) -> Result<Json<AdminSettingsVersion>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    let record = state
        .store
        .get_settings_version(version)
        .await?
        .ok_or_else(|| ApiError::NotFound("settings version not found".into()))?;
    Ok(Json(version_info(record)))
}

#[utoipa::path(
    get,
    path = "/v1/admin/settings/export",
    operation_id = "exportSettings",
    tag = "admin",
    summary = "Export current runtime settings as TOML",
    responses((status = 200, description = "Successful response", body = AdminSettingsExport))
)]
pub(crate) async fn export_settings(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
) -> Result<Json<AdminSettingsExport>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    let (version, document) = current_settings(&state).await?;
    let toml = export_toml(&document).map_err(ApiError::Internal)?;
    Ok(Json(AdminSettingsExport { version, toml }))
}

#[utoipa::path(
    get,
    path = "/v1/admin/settings/status",
    operation_id = "getSettingsStatus",
    tag = "admin",
    summary = "Report applied settings versions and node alerts",
    responses((status = 200, description = "Successful response", body = AdminSettingsStatus))
)]
pub(crate) async fn settings_status(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
) -> Result<Json<AdminSettingsStatus>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    let (nodes, alerts, applied_version) =
        crate::settings::status(&state.store, &state.settings).await?;
    Ok(Json(AdminSettingsStatus {
        applied_version,
        nodes: nodes
            .into_iter()
            .map(|node| AdminSettingsNodeStatus {
                node_id: node.node_id,
                role: node.role,
                applied_version: node.applied_version,
                last_good_version: node.last_good_version,
                last_error: node.last_error,
                reported_at: node.reported_at,
            })
            .collect(),
        alerts: alerts
            .into_iter()
            .map(|alert| AdminSettingsAlert {
                id: alert.id,
                node_id: alert.node_id,
                attempted_version: alert.attempted_version,
                last_good_version: alert.last_good_version,
                error: alert.error,
                created_at: alert.created_at,
            })
            .collect(),
    }))
}

fn tenant_override_info(
    tenant_id: TenantId,
    record: Option<TenantSettingOverrideRecord>,
    updated_at: String,
) -> AdminTenantSettings {
    match record {
        Some(record) => AdminTenantSettings {
            tenant_id: tenant_id.0,
            limits: record.limits,
            spend_reset_period: record.spend_reset_period,
            markup_bps: record.markup_bps,
            compliance_level: record.compliance_level,
            allowed_models: record.allowed_models,
            retention: record.retention,
            reason: record.reason,
            updated_by: record.updated_by,
            updated_at: record.updated_at,
        },
        None => AdminTenantSettings {
            tenant_id: tenant_id.0,
            limits: BTreeMap::new(),
            spend_reset_period: None,
            markup_bps: None,
            compliance_level: None,
            allowed_models: Vec::new(),
            retention: BTreeMap::new(),
            reason: None,
            updated_by: None,
            updated_at,
        },
    }
}

#[utoipa::path(
    get,
    path = "/v1/admin/tenants/{tenant_id}/settings",
    operation_id = "getTenantSettings",
    tag = "admin",
    summary = "Get per-tenant settings overrides",
    params(("tenant_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = AdminTenantSettings))
)]
pub(crate) async fn get_tenant_settings(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(tenant_id): Path<Uuid>,
) -> Result<Json<AdminTenantSettings>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    let tenant = state
        .store
        .get_tenant(TenantId(tenant_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("tenant not found".into()))?;
    let record = state
        .store
        .get_tenant_setting_override(TenantId(tenant_id))
        .await?;
    Ok(Json(tenant_override_info(
        TenantId(tenant_id),
        record,
        tenant.updated_at,
    )))
}

#[utoipa::path(
    put,
    path = "/v1/admin/tenants/{tenant_id}/settings",
    operation_id = "putTenantSettings",
    tag = "admin",
    summary = "Replace per-tenant settings overrides",
    params(("tenant_id" = Uuid, Path)),
    request_body = AdminTenantSettingsRequest,
    responses((status = 200, description = "Successful response", body = AdminTenantSettings))
)]
pub(crate) async fn put_tenant_settings(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(tenant_id): Path<Uuid>,
    Json(request): Json<AdminTenantSettingsRequest>,
) -> Result<Json<AdminTenantSettings>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsWrite)?;
    let tenant_id = TenantId(tenant_id);
    let tenant = state
        .store
        .get_tenant(tenant_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("tenant not found".into()))?;
    let before = state.store.get_tenant_setting_override(tenant_id).await?;
    let limits = request.limits.unwrap_or_default();
    for (dimension, limit) in &limits {
        if !crate::quotas::valid_dimension(dimension) {
            return Err(ApiError::BadRequest(format!(
                "unknown quota dimension '{dimension}'"
            )));
        }
        if *limit < -1 {
            return Err(ApiError::BadRequest(format!(
                "limit for '{dimension}' must be -1 or greater"
            )));
        }
    }
    if let Some(period) = request.spend_reset_period.as_deref()
        && !SPEND_RESET_PERIODS.contains(&period)
    {
        return Err(ApiError::BadRequest(
            "spend_reset_period must be daily, weekly, monthly, or yearly".into(),
        ));
    }
    if let Some(markup) = request.markup_bps
        && !(0..=100_000).contains(&markup)
    {
        return Err(ApiError::BadRequest(
            "markup_bps must be between 0 and 100000".into(),
        ));
    }
    let compliance_level = match request.compliance_level.as_deref() {
        Some(value) => Some(
            ComplianceLevel::parse(value)
                .map_err(|error| ApiError::BadRequest(error.to_string()))?,
        ),
        None => None,
    };
    let deployment = state.compliance.effective_settings().await;
    let mut loosening = false;
    if let Some(level) = compliance_level {
        if level > deployment.loosest_level {
            return Err(ApiError::BadRequest(format!(
                "tenant compliance level '{level}' is looser than the deployment ceiling '{}'",
                deployment.loosest_level
            )));
        }
        loosening = level > deployment.default_level;
    }
    let retention = request.retention.unwrap_or_default();
    for key in retention.keys() {
        if !RETENTION_KEYS.contains(&key.as_str()) {
            return Err(ApiError::BadRequest(format!(
                "unknown tenant retention class '{key}'"
            )));
        }
    }
    let allowed_models = request.allowed_models.unwrap_or_default();
    let mut seen_models = BTreeSet::new();
    for model in &allowed_models {
        if model.trim().is_empty() || model.chars().count() > 128 {
            return Err(ApiError::BadRequest(
                "allowed_models entries must contain 1 to 128 characters".into(),
            ));
        }
        if !seen_models.insert(model.clone()) {
            return Err(ApiError::BadRequest(format!(
                "duplicate allowed model '{model}'"
            )));
        }
    }
    if !allowed_models.is_empty()
        && let Some(pipeline) = &state.pipeline
    {
        let known = pipeline.known_models().await;
        for model in &allowed_models {
            let matched = known.iter().any(|binding| {
                model == &binding.id || *model == format!("{}@{}", binding.id, binding.version)
            });
            if !matched {
                return Err(ApiError::BadRequest(format!(
                    "unknown allowed model '{model}'"
                )));
            }
        }
    }
    let reason = request
        .reason
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    if loosening {
        require_admin(&caller, AdminAccess::SettingsDangerous).map_err(|_| {
            ApiError::ForbiddenMessage(
                "loosening tenant compliance requires full admin permission".into(),
            )
        })?;
        if reason.is_none() {
            return Err(ApiError::BadRequest(
                "a non-empty reason is required to loosen tenant compliance".into(),
            ));
        }
    }
    let updated = state
        .store
        .upsert_tenant_setting_override_with_retention(
            tenant_id,
            &limits,
            request.spend_reset_period.as_deref(),
            request.markup_bps,
            compliance_level.map(|level| level.as_str()),
            &allowed_models,
            &retention,
            reason.as_deref(),
            Some(&author(&caller)),
        )
        .await?;
    state.store.clear_tenant_quota_policies(tenant_id).await?;
    for (dimension, limit) in &limits {
        state
            .store
            .upsert_quota_policy(
                tenant_id,
                "tenant",
                &tenant_id.to_string(),
                dimension,
                *limit,
            )
            .await?;
    }
    audit(
        &state,
        &caller,
        Some(tenant_id),
        "tenant.settings.update",
        "tenant_settings",
        &tenant_id.to_string(),
        before.as_ref().map_or(Value::Null, tenant_override_audit),
        tenant_override_audit(&updated),
    )
    .await?;
    Ok(Json(tenant_override_info(
        tenant_id,
        Some(updated),
        tenant.updated_at,
    )))
}

#[utoipa::path(
    delete,
    path = "/v1/admin/tenants/{tenant_id}/settings",
    operation_id = "deleteTenantSettings",
    tag = "admin",
    summary = "Delete per-tenant settings overrides",
    params(("tenant_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = DeletedResource))
)]
pub(crate) async fn delete_tenant_settings(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(tenant_id): Path<Uuid>,
) -> Result<Json<DeletedResource>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsWrite)?;
    let tenant_id = TenantId(tenant_id);
    if state.store.get_tenant(tenant_id).await?.is_none() {
        return Err(ApiError::NotFound("tenant not found".into()));
    }
    let before = state
        .store
        .get_tenant_setting_override(tenant_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("tenant settings override not found".into()))?;
    let deleted = state
        .store
        .delete_tenant_setting_override(tenant_id)
        .await?;
    if deleted {
        state.store.clear_tenant_quota_policies(tenant_id).await?;
        let defaults = state.store.tenant_default_limits().await?;
        for (dimension, limit) in defaults {
            state
                .store
                .upsert_quota_policy(
                    tenant_id,
                    "tenant",
                    &tenant_id.to_string(),
                    &dimension,
                    limit,
                )
                .await?;
        }
    }
    audit(
        &state,
        &caller,
        Some(tenant_id),
        "tenant.settings.delete",
        "tenant_settings",
        &tenant_id.to_string(),
        tenant_override_audit(&before),
        json!({"deleted": deleted}),
    )
    .await?;
    Ok(Json(DeletedResource { deleted }))
}

fn tenant_override_audit(record: &TenantSettingOverrideRecord) -> Value {
    json!({
        "tenant_id": record.tenant_id.0,
        "limits": record.limits,
        "spend_reset_period": record.spend_reset_period,
        "markup_bps": record.markup_bps,
        "compliance_level": record.compliance_level,
        "allowed_models": record.allowed_models,
        "retention": record.retention,
        "reason": record.reason,
        "updated_by": record.updated_by,
    })
}
