//! Budget alert handlers, delivery evaluation, and periodic processing.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use chrono::{DateTime, SecondsFormat, Utc};
use rust_decimal::Decimal;
use sap_domain::TenantId;
use sap_domain::cost::parse_decimal;
use sap_store::{
    BudgetAlertEventRecord, BudgetAlertTransition, Store, StoreError, TenantBudgetAlertsStatus,
};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{AdminAccess, AuthCaller};
use crate::email::EmailRuntime;
use crate::email_messages::{EmailMessageError, enqueue_budget_alert_messages_tx};
use crate::shutdown::{Shutdown, wait_for_drain};
use crate::spend::{audit_spend, decimal_text, optional_decimal_text};
use crate::wire::{
    BudgetAlertAmountInfo, BudgetAlertHistory, BudgetAlertHistoryItem, BudgetAlertsInfo,
    SetBudgetAlertsRequest, SpendPeriodInfo,
};

fn ts(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Parses alert amounts from API strings.
pub(crate) fn parse_alert_amounts(values: &[String]) -> Result<Vec<Decimal>, ApiError> {
    values
        .iter()
        .map(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(ApiError::BadRequest(
                    "alert amounts must not be empty".into(),
                ));
            }
            let parsed = parse_decimal(trimmed)
                .map_err(|error| ApiError::BadRequest(format!("invalid alert amount: {error}")))?;
            if parsed <= Decimal::ZERO {
                return Err(ApiError::BadRequest(
                    "alert amounts must be greater than zero".into(),
                ));
            }
            Ok(parsed)
        })
        .collect()
}

fn alerts_info(status: TenantBudgetAlertsStatus) -> BudgetAlertsInfo {
    let record = &status.status.record;
    BudgetAlertsInfo {
        tenant_id: record.tenant_id.0,
        admin_limit_usd: optional_decimal_text(record.admin_limit_usd),
        tenant_limit_usd: optional_decimal_text(record.tenant_limit_usd),
        effective_limit_usd: optional_decimal_text(status.status.effective_limit_usd),
        current_spend_usd: decimal_text(status.status.current_spend_usd),
        reserved_spend_usd: decimal_text(status.status.reserved_spend_usd),
        period: SpendPeriodInfo {
            length: record.period_length,
            unit: record.period_unit,
            start_date: record
                .period_start
                .date_naive()
                .format("%Y-%m-%d")
                .to_string(),
            period_start: ts(record.period_start),
            next_reset_at: ts(record.next_reset_at),
        },
        alerts: status
            .alerts
            .into_iter()
            .map(|alert| BudgetAlertAmountInfo {
                amount_usd: decimal_text(alert.amount_usd),
                active: alert.active,
            })
            .collect(),
        updated_at: record.updated_at.clone(),
    }
}

fn history_item(event: BudgetAlertEventRecord) -> BudgetAlertHistoryItem {
    BudgetAlertHistoryItem {
        id: event.id,
        batch_id: event.batch_id,
        tenant_id: event.tenant_id.0,
        kind: event.kind,
        threshold_usd: optional_decimal_text(event.threshold_usd),
        current_spend_usd: decimal_text(event.current_spend_usd),
        limit_usd: optional_decimal_text(event.limit_usd),
        period_start: event.period_start,
        triggered_at: event.triggered_at,
    }
}

fn info_value(info: &BudgetAlertsInfo) -> Value {
    serde_json::to_value(info).unwrap_or(Value::Null)
}

/// Evaluates one tenant's alerts and enqueues emails in the same transaction.
///
/// The store inserts unique history rows and the tenant webhook event under the
/// spend-row lock, so replicas and retries cannot fire an alert twice.
pub async fn process_tenant_budget_alerts(
    store: &Store,
    email: Option<&EmailRuntime>,
    tenant_id: TenantId,
    now: DateTime<Utc>,
) -> Result<Option<BudgetAlertTransition>, StoreError> {
    let mut tx = store.pool().begin().await.map_err(StoreError::Database)?;
    let transition = store
        .evaluate_budget_alerts_tx(&mut tx, tenant_id, now)
        .await?;
    let Some(transition) = transition else {
        tx.commit().await.map_err(StoreError::Database)?;
        return Ok(None);
    };
    if let Some(runtime) = email {
        let thresholds: Vec<String> = transition
            .fired_thresholds_usd
            .iter()
            .map(|amount| decimal_text(*amount))
            .collect();
        match enqueue_budget_alert_messages_tx(
            store,
            &runtime.config.messages,
            &mut tx,
            tenant_id,
            transition.batch_id,
            &thresholds,
            transition.limit_reached,
        )
        .await
        {
            Ok(_) => {}
            Err(
                EmailMessageError::Configuration(message) | EmailMessageError::Validation(message),
            ) => {
                tracing::warn!(%message, tenant_id = %tenant_id.0, "budget alert email skipped");
            }
            Err(EmailMessageError::Store(error)) => return Err(error),
        }
    }
    tx.commit().await.map_err(StoreError::Database)?;
    Ok(Some(transition))
}

/// Evaluates budget alerts for every tenant with a spend row.
pub async fn process_all_budget_alerts(
    store: &Store,
    email: Option<&EmailRuntime>,
) -> Result<usize, StoreError> {
    let tenant_ids = store.budget_alert_tenant_ids().await?;
    let mut processed = 0;
    for tenant_id in tenant_ids {
        match process_tenant_budget_alerts(store, email, tenant_id, Utc::now()).await {
            Ok(Some(_)) => processed += 1,
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, tenant_id = %tenant_id.0, "budget alert evaluation failed");
            }
        }
    }
    Ok(processed)
}

/// Periodically evaluates tenant budget alerts until shutdown drains.
pub async fn run(store: Store, email: Option<Arc<EmailRuntime>>, shutdown: Shutdown) {
    let mut drain = shutdown.subscribe();
    let mut tick = tokio::time::interval(Duration::from_secs(60));
    loop {
        tokio::select! {
            () = wait_for_drain(&mut drain) => return,
            _ = tick.tick() => {}
        }
        if let Err(error) = process_all_budget_alerts(&store, email.as_deref()).await {
            tracing::warn!(%error, "budget alert scan failed");
        }
    }
}

/// Returns tenant alert settings, active state, and current spend.
#[utoipa::path(
    get,
    path = "/v1/budget-alerts",
    operation_id = "getBudgetAlerts",
    tag = "billing",
    summary = "Get tenant budget alert settings, active state, and current spend",
    responses((status = 200, description = "Successful response", body = BudgetAlertsInfo))
)]
pub(crate) async fn get_budget_alerts(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
) -> Result<Json<BudgetAlertsInfo>, ApiError> {
    caller.require_tenant_any(&["usage:read", "limits:manage"])?;
    let tenant_id = caller.tenant_id.ok_or(ApiError::Forbidden)?;
    let status = state.store.tenant_budget_alerts_status(tenant_id).await?;
    Ok(Json(alerts_info(status)))
}

/// Replaces the tenant's alert amounts.
#[utoipa::path(
    put,
    path = "/v1/budget-alerts",
    operation_id = "setBudgetAlerts",
    tag = "billing",
    summary = "Set tenant budget alert amounts",
    request_body = SetBudgetAlertsRequest,
    responses((status = 200, description = "Successful response", body = BudgetAlertsInfo))
)]
pub(crate) async fn set_budget_alerts(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Json(request): Json<SetBudgetAlertsRequest>,
) -> Result<Json<BudgetAlertsInfo>, ApiError> {
    caller.require_tenant_scope("limits:manage")?;
    let tenant_id = caller.tenant_id.ok_or(ApiError::Forbidden)?;
    let amounts = parse_alert_amounts(&request.alert_amounts_usd)?;
    let before = alerts_info(state.store.tenant_budget_alerts_status(tenant_id).await?);
    let status = state
        .store
        .set_tenant_budget_alerts(tenant_id, &amounts)
        .await?;
    let after = alerts_info(status);
    audit_spend(
        &state,
        &caller,
        tenant_id,
        "spend.alerts.set",
        info_value(&before),
        json!({"after": info_value(&after), "reason": request.reason}),
    )
    .await?;
    Ok(Json(after))
}

/// Lists tenant budget alert history.
#[utoipa::path(
    get,
    path = "/v1/budget-alerts/history",
    operation_id = "listBudgetAlertHistory",
    tag = "billing",
    summary = "List tenant budget alert history",
    responses((status = 200, description = "Successful response", body = BudgetAlertHistory))
)]
pub(crate) async fn list_budget_alert_history(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
) -> Result<Json<BudgetAlertHistory>, ApiError> {
    caller.require_tenant_any(&["usage:read", "limits:manage"])?;
    let tenant_id = caller.tenant_id.ok_or(ApiError::Forbidden)?;
    let items = state
        .store
        .budget_alert_history(tenant_id, 100)
        .await?
        .into_iter()
        .map(history_item)
        .collect();
    Ok(Json(BudgetAlertHistory { items }))
}

/// Returns a tenant's alert settings, active state, and current spend as admin.
#[utoipa::path(
    get,
    path = "/v1/admin/tenants/{tenant_id}/budget-alerts",
    operation_id = "getAdminBudgetAlerts",
    tag = "admin",
    summary = "Get a tenant's budget alert settings, active state, and current spend",
    params(("tenant_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = BudgetAlertsInfo))
)]
pub(crate) async fn get_admin_budget_alerts(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(tenant_id): Path<Uuid>,
) -> Result<Json<BudgetAlertsInfo>, ApiError> {
    caller.require_admin(AdminAccess::TenantsRead)?;
    let status = state
        .store
        .tenant_budget_alerts_status(TenantId(tenant_id))
        .await?;
    Ok(Json(alerts_info(status)))
}

/// Replaces a tenant's alert amounts as admin.
#[utoipa::path(
    put,
    path = "/v1/admin/tenants/{tenant_id}/budget-alerts",
    operation_id = "setAdminBudgetAlerts",
    tag = "admin",
    summary = "Set a tenant's budget alert amounts",
    params(("tenant_id" = Uuid, Path)),
    request_body = SetBudgetAlertsRequest,
    responses((status = 200, description = "Successful response", body = BudgetAlertsInfo))
)]
pub(crate) async fn set_admin_budget_alerts(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(tenant_id): Path<Uuid>,
    Json(request): Json<SetBudgetAlertsRequest>,
) -> Result<Json<BudgetAlertsInfo>, ApiError> {
    caller.require_admin(AdminAccess::TenantsWrite)?;
    let tenant_id = TenantId(tenant_id);
    let amounts = parse_alert_amounts(&request.alert_amounts_usd)?;
    let before = alerts_info(state.store.tenant_budget_alerts_status(tenant_id).await?);
    let status = state
        .store
        .set_tenant_budget_alerts(tenant_id, &amounts)
        .await?;
    let after = alerts_info(status);
    audit_spend(
        &state,
        &caller,
        tenant_id,
        "spend.admin_alerts.set",
        info_value(&before),
        json!({"after": info_value(&after), "reason": request.reason}),
    )
    .await?;
    Ok(Json(after))
}

/// Lists a tenant's budget alert history as admin.
#[utoipa::path(
    get,
    path = "/v1/admin/tenants/{tenant_id}/budget-alerts/history",
    operation_id = "listAdminBudgetAlertHistory",
    tag = "admin",
    summary = "List a tenant's budget alert history",
    params(("tenant_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = BudgetAlertHistory))
)]
pub(crate) async fn list_admin_budget_alert_history(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(tenant_id): Path<Uuid>,
) -> Result<Json<BudgetAlertHistory>, ApiError> {
    caller.require_admin(AdminAccess::TenantsRead)?;
    let items = state
        .store
        .budget_alert_history(TenantId(tenant_id), 100)
        .await?
        .into_iter()
        .map(history_item)
        .collect();
    Ok(Json(BudgetAlertHistory { items }))
}
