//! Admin email delivery statistics, suppressions, and audit actions.

use axum::Json;
use axum::extract::{Path, Query, State};
use sap_domain::TenantId;
use sap_store::{EmailStatsFilter, NewAdminAudit};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{AdminAccess, AuthCaller, Caller};
use crate::wire::{
    AdminEmailStats, AdminEmailStatsRow, AdminEmailSuppression, AdminEmailSuppressionList,
    DeletedResource,
};

fn require_admin(caller: &Caller, access: AdminAccess) -> Result<(), ApiError> {
    caller.require_admin(access).map_err(Into::into)
}

fn validate_timestamp(value: Option<&str>, name: &str) -> Result<(), ApiError> {
    if let Some(value) = value
        && chrono::DateTime::parse_from_rfc3339(value).is_err()
    {
        return Err(ApiError::BadRequest(format!("invalid {name} timestamp")));
    }
    Ok(())
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct EmailStatsQuery {
    #[serde(default)]
    tenant_id: Option<Uuid>,
    #[serde(default)]
    message_type: Option<String>,
    #[serde(default)]
    after: Option<String>,
    #[serde(default)]
    before: Option<String>,
}

/// Returns counts, failures, bounces/complaints, and admin-only cost grouped by
/// message type and tenant ID. Never returns addresses or message content.
#[utoipa::path(
    get,
    path = "/v1/admin/email/stats",
    operation_id = "getAdminEmailStats",
    tag = "admin",
    summary = "Get admin email delivery statistics",
    params(EmailStatsQuery),
    responses((status = 200, description = "Successful response", body = AdminEmailStats))
)]
pub(crate) async fn email_stats(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<EmailStatsQuery>,
) -> Result<Json<AdminEmailStats>, ApiError> {
    require_admin(&caller, AdminAccess::AuditRead)?;
    validate_timestamp(query.after.as_deref(), "after")?;
    validate_timestamp(query.before.as_deref(), "before")?;
    let rows = state
        .store
        .email_delivery_stats(&EmailStatsFilter {
            tenant_id: query.tenant_id.map(TenantId),
            message_type: query.message_type,
            after: query.after,
            before: query.before,
        })
        .await?;
    let backend = state
        .email
        .as_ref()
        .map(|runtime| runtime.config.backend_name().to_owned());
    Ok(Json(AdminEmailStats {
        configured: state.email.is_some(),
        backend,
        rows: rows
            .into_iter()
            .map(|row| AdminEmailStatsRow {
                message_type: row.message_type,
                tenant_id: row.tenant_id,
                total: row.total,
                pending: row.pending,
                sent: row.sent,
                failed: row.failed,
                blocked: row.blocked,
                attempts: row.attempts,
                bounced: row.bounced,
                complained: row.complained,
                cost_usd: row.cost_usd.normalize().to_string(),
            })
            .collect(),
    }))
}

/// Lists bounce/complaint suppression hashes and status without addresses.
#[utoipa::path(
    get,
    path = "/v1/admin/email/suppressions",
    operation_id = "listAdminEmailSuppressions",
    tag = "admin",
    summary = "List email bounce and complaint suppressions",
    responses((status = 200, description = "Successful response", body = AdminEmailSuppressionList))
)]
pub(crate) async fn list_suppressions(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
) -> Result<Json<AdminEmailSuppressionList>, ApiError> {
    require_admin(&caller, AdminAccess::AuditRead)?;
    let rows = state.store.list_email_suppressions().await?;
    Ok(Json(AdminEmailSuppressionList {
        suppressions: rows
            .into_iter()
            .map(|row| AdminEmailSuppression {
                address_hash: row.address_hash,
                reason: row.reason,
                provider_message_id: row.provider_message_id,
                created_at: row.created_at,
                updated_at: row.updated_at,
                cleared_at: row.cleared_at,
            })
            .collect(),
    }))
}

/// Clears one bounce/complaint suppression by its keyed address hash.
#[utoipa::path(
    delete,
    path = "/v1/admin/email/suppressions/{address_hash}",
    operation_id = "clearAdminEmailSuppression",
    tag = "admin",
    summary = "Clear an email bounce or complaint suppression",
    params(("address_hash" = String, Path)),
    responses((status = 200, description = "Successful response", body = DeletedResource))
)]
pub(crate) async fn clear_suppression(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(address_hash): Path<String>,
) -> Result<Json<DeletedResource>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsWrite)?;
    let cleared = state.store.clear_email_suppression(&address_hash).await?;
    if !cleared {
        return Err(ApiError::NotFound(
            "active email suppression not found".into(),
        ));
    }
    state
        .store
        .record_admin_audit(&NewAdminAudit {
            actor_principal_id: caller.principal_id,
            actor_key_id: caller.credential_id,
            reported_actor: caller.reported_actor.clone(),
            tenant_id: None,
            action: "email.suppression.clear".into(),
            target_type: "email_suppression".into(),
            target_id: address_hash.to_ascii_lowercase(),
            details: json!({"cleared": true}),
        })
        .await?;
    Ok(Json(DeletedResource { deleted: true }))
}
