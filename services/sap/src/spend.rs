//! Spend-limit handlers, status formatting, and expected-cost helpers.

use axum::Json;
use axum::extract::{Path, State};
use chrono::{NaiveDate, Utc};
use rust_decimal::Decimal;
use sap_domain::cost::{EstimateRequest, PricingEngine, UsageQuantities, parse_decimal};
use sap_domain::{AudioObjectId, ResetUnit, TenantId};
use sap_store::{NewAdminAudit, SpendDefaultsInput, StoreError, TenantSpendStatus};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{AdminAccess, AuthCaller, Caller};
use crate::wire::{
    PendingSpendPeriodInfo, SetSpendLimitRequest, SetSpendPeriodRequest, SpendDefaultsInfo,
    SpendLimitInfo, SpendPeriodInfo, UpdateSpendDefaultsRequest,
};

/// Nominal audio duration reserved for a newly accepted live session.
pub(crate) const DEFAULT_LIVE_SESSION_ESTIMATE_SECONDS: f64 = 60.0;

fn require_admin(caller: &Caller, access: AdminAccess) -> Result<(), ApiError> {
    caller.require_admin(access).map_err(Into::into)
}

fn tenant_caller(caller: &Caller) -> Result<TenantId, ApiError> {
    caller.tenant_id.ok_or(ApiError::Forbidden)
}

pub(crate) fn decimal_text(value: Decimal) -> String {
    value.normalize().to_string()
}

pub(crate) fn optional_decimal_text(value: Option<Decimal>) -> Option<String> {
    value.map(decimal_text)
}

fn parse_limit(value: Option<&str>, field: &str) -> Result<Option<Decimal>, ApiError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("unlimited") {
        return Ok(None);
    }
    let parsed = parse_decimal(trimmed)
        .map_err(|error| ApiError::BadRequest(format!("invalid {field}: {error}")))?;
    if parsed < Decimal::ZERO {
        return Err(ApiError::BadRequest(format!(
            "{field} must not be negative"
        )));
    }
    Ok(Some(parsed))
}

fn parse_date(value: Option<&str>, field: &str) -> Result<Option<NaiveDate>, ApiError> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| {
            NaiveDate::parse_from_str(value, "%Y-%m-%d")
                .map_err(|_| ApiError::BadRequest(format!("{field} must be YYYY-MM-DD")))
        })
        .transpose()
}

fn status_info(status: TenantSpendStatus) -> SpendLimitInfo {
    let record = &status.record;
    let start_date = record
        .period_start
        .date_naive()
        .format("%Y-%m-%d")
        .to_string();
    let pending_period = record
        .pending
        .as_ref()
        .map(|pending| PendingSpendPeriodInfo {
            length: pending.length,
            unit: pending.unit,
            start_date: pending
                .effective_at
                .date_naive()
                .format("%Y-%m-%d")
                .to_string(),
            effective_at: sap_store_format_ts(pending.effective_at),
        });
    SpendLimitInfo {
        tenant_id: record.tenant_id.0,
        admin_limit_usd: optional_decimal_text(record.admin_limit_usd),
        tenant_limit_usd: optional_decimal_text(record.tenant_limit_usd),
        effective_limit_usd: optional_decimal_text(status.effective_limit_usd),
        current_spend_usd: decimal_text(status.current_spend_usd),
        reserved_spend_usd: decimal_text(status.reserved_spend_usd),
        period: SpendPeriodInfo {
            length: record.period_length,
            unit: record.period_unit,
            start_date,
            period_start: sap_store_format_ts(record.period_start),
            next_reset_at: sap_store_format_ts(record.next_reset_at),
        },
        pending_period,
        updated_at: record.updated_at.clone(),
    }
}

fn sap_store_format_ts(value: chrono::DateTime<Utc>) -> String {
    value.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn defaults_info(defaults: sap_store::TenantSpendDefaults) -> SpendDefaultsInfo {
    SpendDefaultsInfo {
        admin_limit_usd: optional_decimal_text(defaults.admin_limit_usd),
        tenant_limit_usd: optional_decimal_text(defaults.tenant_limit_usd),
        period_unit: defaults.period_unit,
        period_length: defaults.period_length,
        period_start_date: defaults.period_start_date.format("%Y-%m-%d").to_string(),
        alert_amounts_usd: defaults
            .alert_amounts_usd
            .into_iter()
            .map(decimal_text)
            .collect(),
        updated_at: defaults.updated_at,
    }
}

pub(crate) fn info_value(info: &SpendLimitInfo) -> Value {
    serde_json::to_value(info).unwrap_or(Value::Null)
}

pub(crate) async fn audit_spend(
    state: &AppState,
    caller: &Caller,
    tenant_id: TenantId,
    action: &str,
    before: Value,
    after: Value,
) -> Result<(), ApiError> {
    state
        .store
        .record_admin_audit(&NewAdminAudit {
            actor_principal_id: caller.principal_id,
            actor_key_id: caller.credential_id,
            reported_actor: caller.reported_actor.clone(),
            tenant_id: Some(tenant_id),
            action: action.to_owned(),
            target_type: "tenant".to_owned(),
            target_id: tenant_id.to_string(),
            details: json!({"before": before, "after": after}),
        })
        .await?;
    Ok(())
}

/// Computes expected tenant price for new work, or zero when unpriced.
pub(crate) async fn expected_tenant_cost(
    state: &AppState,
    tenant_id: TenantId,
    mut request: EstimateRequest,
) -> Decimal {
    let base = crate::costs::configured_price_book();
    let book = match state.store.effective_price_book(&base, None).await {
        Ok(book) => book,
        Err(error) => {
            tracing::warn!(%error, "failed to load cost price book for spend reservation");
            base
        }
    };
    let markup = state
        .store
        .tenant_markup_at(tenant_id, None)
        .await
        .unwrap_or(Decimal::ZERO);
    request.tenant_markup_percent = markup;
    let engine = PricingEngine::new(book);
    match engine.estimate_expected_cost(&request) {
        Ok(cost) => cost.tenant_price_usd,
        Err(error) => {
            tracing::warn!(%error, operation = %request.operation, "expected cost estimate failed");
            Decimal::ZERO
        }
    }
}

pub(crate) async fn expected_job_cost(
    state: &AppState,
    owner: sap_domain::ResourceOwner,
    audio_id: AudioObjectId,
) -> Decimal {
    let Ok(Some(audio)) = state.store.get_audio(owner, audio_id).await else {
        return Decimal::ZERO;
    };
    let audio_seconds =
        crate::usage::estimate_audio_seconds(audio.size_bytes.max(0) as u64, &audio.media_type);
    expected_tenant_cost(
        state,
        owner.tenant_id,
        EstimateRequest {
            operation: "transcribe".into(),
            quantities: UsageQuantities::new().with("audio_seconds", audio_seconds),
            ..EstimateRequest::default()
        },
    )
    .await
}

pub(crate) async fn expected_upload_cost(
    state: &AppState,
    tenant_id: TenantId,
    bytes: u64,
) -> Decimal {
    expected_tenant_cost(
        state,
        tenant_id,
        EstimateRequest {
            operation: "upload_audio".into(),
            quantities: UsageQuantities::new().with("bytes", bytes as f64),
            ..EstimateRequest::default()
        },
    )
    .await
}

pub(crate) async fn expected_tts_cost(
    state: &AppState,
    tenant_id: TenantId,
    characters: usize,
) -> Decimal {
    expected_tenant_cost(
        state,
        tenant_id,
        EstimateRequest {
            operation: "synthesize".into(),
            quantities: UsageQuantities::new().with("characters", characters as f64),
            ..EstimateRequest::default()
        },
    )
    .await
}

pub(crate) async fn expected_chat_cost(
    state: &AppState,
    tenant_id: TenantId,
    tokens: i64,
) -> Decimal {
    expected_tenant_cost(
        state,
        tenant_id,
        EstimateRequest {
            operation: "chat".into(),
            quantities: UsageQuantities::new().with("tokens", tokens as f64),
            ..EstimateRequest::default()
        },
    )
    .await
}

pub(crate) async fn expected_live_cost(state: &AppState, tenant_id: TenantId) -> Decimal {
    expected_tenant_cost(
        state,
        tenant_id,
        EstimateRequest {
            operation: "transcribe_live".into(),
            quantities: UsageQuantities::new()
                .with("audio_seconds", DEFAULT_LIVE_SESSION_ESTIMATE_SECONDS),
            ..EstimateRequest::default()
        },
    )
    .await
}

pub(crate) async fn expected_embed_cost(
    state: &AppState,
    tenant_id: TenantId,
    bytes: u64,
    media_type: &str,
) -> Decimal {
    let audio_seconds = crate::usage::estimate_audio_seconds(bytes, media_type);
    expected_tenant_cost(
        state,
        tenant_id,
        EstimateRequest {
            operation: "embed".into(),
            quantities: UsageQuantities::new().with("audio_seconds", audio_seconds),
            ..EstimateRequest::default()
        },
    )
    .await
}

/// Returns the tenant's spend limit, reset period, and current spend.
#[utoipa::path(
    get,
    path = "/v1/spend-limit",
    operation_id = "getSpendLimit",
    tag = "billing",
    summary = "Get the tenant spend limit, reset period, and current spend",
    responses((status = 200, description = "Successful response", body = SpendLimitInfo))
)]
pub(crate) async fn get_spend_limit(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
) -> Result<Json<SpendLimitInfo>, ApiError> {
    caller.require_tenant_any(&["usage:read", "limits:manage"])?;
    let tenant_id = tenant_caller(&caller)?;
    let status = state.store.tenant_spend_status(tenant_id).await?;
    Ok(Json(status_info(status)))
}

/// Sets or removes the tenant's own spend limit.
#[utoipa::path(
    put,
    path = "/v1/spend-limit",
    operation_id = "setSpendLimit",
    tag = "billing",
    summary = "Set or remove the tenant self-limit",
    request_body = SetSpendLimitRequest,
    responses((status = 200, description = "Successful response", body = SpendLimitInfo))
)]
pub(crate) async fn set_spend_limit(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Json(request): Json<SetSpendLimitRequest>,
) -> Result<Json<SpendLimitInfo>, ApiError> {
    caller.require_tenant_scope("limits:manage")?;
    let tenant_id = tenant_caller(&caller)?;
    let limit = parse_limit(request.limit_usd.as_deref(), "limit_usd")?;
    let before = state.store.tenant_spend_status(tenant_id).await?;
    let status = state.store.set_tenant_spend_limit(tenant_id, limit).await?;
    let after = status_info(status);
    audit_spend(
        &state,
        &caller,
        tenant_id,
        "spend.tenant_limit.set",
        info_value(&status_info(before)),
        json!({"after": info_value(&after), "reason": request.reason}),
    )
    .await?;
    Ok(Json(after))
}

/// Removes the tenant's own spend limit (explicit unlimited).
#[utoipa::path(
    delete,
    path = "/v1/spend-limit",
    operation_id = "removeSpendLimit",
    tag = "billing",
    summary = "Remove the tenant self-limit",
    responses((status = 200, description = "Successful response", body = SpendLimitInfo))
)]
pub(crate) async fn delete_spend_limit(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
) -> Result<Json<SpendLimitInfo>, ApiError> {
    caller.require_tenant_scope("limits:manage")?;
    let tenant_id = tenant_caller(&caller)?;
    let before = state.store.tenant_spend_status(tenant_id).await?;
    let status = state.store.set_tenant_spend_limit(tenant_id, None).await?;
    let after = status_info(status);
    audit_spend(
        &state,
        &caller,
        tenant_id,
        "spend.tenant_limit.remove",
        info_value(&status_info(before)),
        info_value(&after),
    )
    .await?;
    Ok(Json(after))
}

/// Returns a tenant's admin maximum, self-limit, period, and current spend.
#[utoipa::path(
    get,
    path = "/v1/admin/tenants/{tenant_id}/spend-limit",
    operation_id = "getAdminSpendLimit",
    tag = "admin",
    summary = "Get a tenant's spend limit, reset period, and current spend",
    params(("tenant_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = SpendLimitInfo))
)]
pub(crate) async fn get_admin_spend_limit(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(tenant_id): Path<Uuid>,
) -> Result<Json<SpendLimitInfo>, ApiError> {
    require_admin(&caller, AdminAccess::TenantsRead)?;
    let status = state.store.tenant_spend_status(TenantId(tenant_id)).await?;
    Ok(Json(status_info(status)))
}

/// Sets or removes a tenant's admin maximum spend limit.
#[utoipa::path(
    put,
    path = "/v1/admin/tenants/{tenant_id}/spend-limit",
    operation_id = "setAdminSpendLimit",
    tag = "admin",
    summary = "Set or remove a tenant's admin spend maximum",
    params(("tenant_id" = Uuid, Path)),
    request_body = SetSpendLimitRequest,
    responses((status = 200, description = "Successful response", body = SpendLimitInfo))
)]
pub(crate) async fn set_admin_spend_limit(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(tenant_id): Path<Uuid>,
    Json(request): Json<SetSpendLimitRequest>,
) -> Result<Json<SpendLimitInfo>, ApiError> {
    require_admin(&caller, AdminAccess::TenantsWrite)?;
    let tenant_id = TenantId(tenant_id);
    let limit = parse_limit(request.limit_usd.as_deref(), "limit_usd")?;
    let before = status_info(state.store.tenant_spend_status(tenant_id).await?);
    let status = state.store.set_admin_spend_limit(tenant_id, limit).await?;
    let after = status_info(status);
    audit_spend(
        &state,
        &caller,
        tenant_id,
        "spend.admin_limit.set",
        info_value(&before),
        json!({"after": info_value(&after), "reason": request.reason}),
    )
    .await?;
    Ok(Json(after))
}

/// Changes a tenant's spend reset period at next reset or immediately.
#[utoipa::path(
    put,
    path = "/v1/admin/tenants/{tenant_id}/spend-period",
    operation_id = "setAdminSpendPeriod",
    tag = "admin",
    summary = "Change a tenant's spend reset period",
    params(("tenant_id" = Uuid, Path)),
    request_body = SetSpendPeriodRequest,
    responses((status = 200, description = "Successful response", body = SpendLimitInfo))
)]
pub(crate) async fn set_admin_spend_period(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(tenant_id): Path<Uuid>,
    Json(request): Json<SetSpendPeriodRequest>,
) -> Result<Json<SpendLimitInfo>, ApiError> {
    require_admin(&caller, AdminAccess::TenantsWrite)?;
    let tenant_id = TenantId(tenant_id);
    let start_date = parse_date(request.start_date.as_deref(), "start_date")?;
    let before = status_info(state.store.tenant_spend_status(tenant_id).await?);
    let status = state
        .store
        .set_spend_reset_period(
            tenant_id,
            request.unit,
            request.length,
            start_date,
            request.start_new_period_now,
        )
        .await?;
    let after = status_info(status);
    audit_spend(
        &state,
        &caller,
        tenant_id,
        "spend.period.set",
        info_value(&before),
        json!({
            "after": info_value(&after),
            "start_new_period_now": request.start_new_period_now,
            "reason": request.reason,
        }),
    )
    .await?;
    Ok(Json(after))
}

/// Returns deployment spend defaults inherited by new tenants.
#[utoipa::path(
    get,
    path = "/v1/admin/spend-defaults",
    operation_id = "getAdminSpendDefaults",
    tag = "admin",
    summary = "Get deployment spend defaults for new tenants",
    responses((status = 200, description = "Successful response", body = SpendDefaultsInfo))
)]
pub(crate) async fn get_admin_spend_defaults(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
) -> Result<Json<SpendDefaultsInfo>, ApiError> {
    require_admin(&caller, AdminAccess::TenantsRead)?;
    Ok(Json(defaults_info(state.store.spend_defaults().await?)))
}

/// Replaces deployment spend defaults, optionally applying them to existing tenants.
#[utoipa::path(
    put,
    path = "/v1/admin/spend-defaults",
    operation_id = "updateAdminSpendDefaults",
    tag = "admin",
    summary = "Update deployment spend defaults for new tenants",
    request_body = UpdateSpendDefaultsRequest,
    responses((status = 200, description = "Successful response", body = SpendDefaultsInfo))
)]
pub(crate) async fn update_admin_spend_defaults(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Json(request): Json<UpdateSpendDefaultsRequest>,
) -> Result<Json<SpendDefaultsInfo>, ApiError> {
    require_admin(&caller, AdminAccess::TenantsWrite)?;
    let existing = state.store.spend_defaults().await?;
    let start_date = parse_date(request.period_start_date.as_deref(), "period_start_date")?
        .unwrap_or(existing.period_start_date);
    let admin_limit = parse_limit(request.admin_limit_usd.as_deref(), "admin_limit_usd")?;
    let tenant_limit = parse_limit(request.tenant_limit_usd.as_deref(), "tenant_limit_usd")?;
    let alert_amounts = request
        .alert_amounts_usd
        .as_ref()
        .map(|values| crate::budget_alerts::parse_alert_amounts(values))
        .transpose()?;
    let before = defaults_info(existing);
    let updated = state
        .store
        .set_spend_defaults(
            &SpendDefaultsInput {
                admin_limit_usd: admin_limit,
                tenant_limit_usd: tenant_limit,
                period_unit: request.period_unit,
                period_length: request.period_length,
                period_start_date: start_date,
                alert_amounts_usd: alert_amounts,
                apply_to_existing: request.apply_to_existing,
            },
            Utc::now(),
        )
        .await?;
    let after = defaults_info(updated);
    state
        .store
        .record_admin_audit(&NewAdminAudit {
            actor_principal_id: caller.principal_id,
            actor_key_id: caller.credential_id,
            reported_actor: caller.reported_actor.clone(),
            tenant_id: None,
            action: "spend.defaults.set".into(),
            target_type: "spend_defaults".into(),
            target_id: "global".into(),
            details: json!({
                "before": serde_json::to_value(&before).unwrap_or(Value::Null),
                "after": serde_json::to_value(&after).unwrap_or(Value::Null),
                "apply_to_existing": request.apply_to_existing,
                "reason": request.reason,
            }),
        })
        .await?;
    Ok(Json(after))
}

// Keep unused import visible for clippy when adding future spend operations.
#[allow(dead_code)]
fn _reset_unit_roundtrip(unit: ResetUnit) -> Option<ResetUnit> {
    ResetUnit::parse(unit.as_str())
}

#[allow(dead_code)]
fn _store_error_marker(error: StoreError) -> String {
    error.to_string()
}
