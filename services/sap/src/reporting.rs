//! Tenant-scoped public usage and cost reporting endpoints.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use rust_decimal::Decimal;
use sap_store::{
    CostReportRow as StoreCostRow, RecordingCostRecord as StoreRecordingCost,
    RecordingCostStatus as StoreRecordingCostStatus, ReportGroup, ReportQuery, ReportStep,
    UsageReportRow as StoreUsageRow, canonical_groups,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::AuthCaller;

const DEFAULT_LIMIT: u32 = 100;
const MAX_LIMIT: u32 = 1000;

/// Query parameters shared by tenant usage and cost reports.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub struct ReportQueryParams {
    /// Inclusive lower bound on occurrence time (RFC 3339).
    pub from: Option<String>,
    /// Exclusive upper bound on occurrence time (RFC 3339).
    pub to: Option<String>,
    /// Inclusive lower bound on recorded time, useful for late adjustments (RFC 3339).
    pub recorded_from: Option<String>,
    /// Exclusive upper bound on recorded time (RFC 3339).
    pub recorded_to: Option<String>,
    /// Filter to one app id (app credentials are always bound to their own app).
    pub app_id: Option<Uuid>,
    /// Filter to one app-scoped internal user id.
    pub user_id: Option<Uuid>,
    /// Filter to one app-scoped user reference.
    pub user_reference: Option<String>,
    /// Filter to one recording id.
    pub recording_id: Option<Uuid>,
    /// Filter to a usage dimension or cost category.
    pub resource_type: Option<String>,
    /// Filter to one metered operation.
    pub operation: Option<String>,
    /// Return only adjustments/corrections when true.
    pub adjustments_only: Option<bool>,
    /// Time bucket step: hour, day or month (default day).
    pub step: Option<String>,
    /// Comma-separated grouping keys: time, app, user, recording, resource_type (default time).
    pub group_by: Option<String>,
    /// Maximum rows to return (1..=1000, default 100).
    pub limit: Option<u32>,
    /// Opaque keyset cursor from a previous page.
    pub cursor: Option<String>,
    /// Response format: json (default) or csv.
    pub format: Option<String>,
}

/// One grouped usage row in a tenant usage report.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct UsageReportRow {
    /// UTC time bucket start when grouped by time.
    pub bucket_start: Option<String>,
    /// Owning app id when grouped by app.
    pub app_id: Option<Uuid>,
    /// App-scoped internal user id when grouped by user.
    pub user_id: Option<Uuid>,
    /// App-scoped user reference when grouped by user (only for the owning app).
    pub user_reference: Option<String>,
    /// Recording id when grouped by recording.
    pub recording_id: Option<Uuid>,
    /// Usage dimension when grouped by resource type.
    pub resource_type: Option<String>,
    /// Net quantity including signed corrections.
    pub quantity: f64,
    /// Signed correction quantity included in `quantity`.
    pub adjustment_quantity: f64,
    /// Number of correction rows included.
    pub adjustments_count: i64,
    /// Whether any included usage row was estimated.
    pub estimated: bool,
    /// Latest recorded-at timestamp in the group.
    pub latest_recorded_at: Option<String>,
}

/// Tenant usage report response.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct UsageReportResponse {
    /// Grouped usage rows.
    pub rows: Vec<UsageReportRow>,
    /// Cursor for the next page, when more rows exist.
    pub next_cursor: Option<String>,
    /// Applied grouping keys in canonical order.
    pub group_by: Vec<String>,
    /// Applied time bucket step.
    pub step: String,
    /// Whether dollar reporting is enabled for this deployment.
    pub dollars_enabled: bool,
}

/// One grouped cost row in a tenant cost report.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct CostReportRow {
    /// UTC time bucket start when grouped by time.
    pub bucket_start: Option<String>,
    /// Owning app id when grouped by app.
    pub app_id: Option<Uuid>,
    /// App-scoped internal user id when grouped by user.
    pub user_id: Option<Uuid>,
    /// App-scoped user reference when grouped by user (only for the owning app).
    pub user_reference: Option<String>,
    /// Recording id when grouped by recording.
    pub recording_id: Option<Uuid>,
    /// Cost category when grouped by resource type.
    pub resource_type: Option<String>,
    /// Summed cost quantity.
    pub quantity: String,
    /// Tenant price including markup, including signed adjustments.
    pub amount_usd: String,
    /// Signed tenant-price adjustments included in `amount_usd`.
    pub adjustments_usd: String,
    /// Number of adjustment rows included.
    pub adjustments_count: i64,
    /// Whether any included line is provisional.
    pub provisional: bool,
    /// Whether any included line is unpriced.
    pub unpriced: bool,
    /// Latest recorded-at timestamp in the group.
    pub latest_recorded_at: Option<String>,
}

/// Tenant cost report response.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct CostReportResponse {
    /// Grouped cost rows.
    pub rows: Vec<CostReportRow>,
    /// Cursor for the next page, when more rows exist.
    pub next_cursor: Option<String>,
    /// Applied grouping keys in canonical order.
    pub group_by: Vec<String>,
    /// Applied time bucket step.
    pub step: String,
    /// Whether dollar reporting is enabled for this deployment.
    pub dollars_enabled: bool,
}

/// Finality status of a recording's tenant cost.
#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecordingCostStatus {
    /// Costs are missing, estimated, or include an unpriced line.
    Provisional,
    /// Every cost line is final and no adjustment exists.
    Final,
    /// A correction adjustment was appended after the original costs.
    Adjusted,
}

/// One append-only adjustment on a recording's cost.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct RecordingCostAdjustment {
    /// Original occurrence time of the corrected usage.
    pub occurred_at: String,
    /// Time the adjustment was recorded.
    pub recorded_at: String,
    /// Signed tenant price including markup.
    pub amount_usd: String,
    /// Operator-provided correction reason.
    pub reason: String,
    /// Cost category of the adjustment.
    pub resource_type: String,
}

/// Tenant-visible cost and finality for one recording.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct RecordingCostResponse {
    /// Recording id.
    pub recording_id: Uuid,
    /// Current finality status.
    pub status: RecordingCostStatus,
    /// Currency code; always USD.
    pub currency: String,
    /// Total tenant price including markup and signed adjustments.
    pub amount_usd: String,
    /// Tenant price of original cost rows, excluding adjustments.
    pub original_amount_usd: String,
    /// Signed tenant price of adjustment rows.
    pub adjustment_amount_usd: String,
    /// Whether any cost line is unpriced.
    pub unpriced: bool,
    /// Append-only adjustments in recorded order.
    pub adjustments: Vec<RecordingCostAdjustment>,
    /// Latest recorded-at timestamp for any included row.
    pub latest_recorded_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReportKind {
    Usage,
    Costs,
}

impl ReportKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Usage => "usage",
            Self::Costs => "costs",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReportFormat {
    Json,
    Csv,
}

struct ParsedReport {
    query: ReportQuery,
    fingerprint: String,
    groups: Vec<ReportGroup>,
    step: ReportStep,
    format: ReportFormat,
}

/// Reads bounded tenant usage. App credentials see their app; tenant admin
/// credentials see every app in their tenant.
#[utoipa::path(
    get,
    path = "/v1/usage",
    operation_id = "getUsage",
    tag = "reporting",
    summary = "Read tenant usage",
    params(ReportQueryParams),
    responses((status = 200, description = "Usage report JSON or CSV", body = UsageReportResponse))
)]
pub(crate) async fn get_usage(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(params): Query<ReportQueryParams>,
) -> Result<Response, ApiError> {
    let (tenant_id, app_id) = caller.reporting_scope()?;
    let parsed = parse_report(params, tenant_id, app_id, ReportKind::Usage)?;
    let page = state.store.usage_report(&parsed.query).await?;
    let rows = page
        .rows
        .into_iter()
        .map(usage_row_response)
        .collect::<Vec<_>>();
    let next_cursor = page
        .next
        .map(|keys| encode_cursor(&parsed.fingerprint, &keys))
        .transpose()
        .map_err(ApiError::Internal)?;
    let dollars_enabled = state.settings.dollars_enabled(true).await;
    let response = UsageReportResponse {
        rows,
        next_cursor: next_cursor.clone(),
        group_by: parsed
            .groups
            .iter()
            .map(|group| group.as_str().to_owned())
            .collect(),
        step: parsed.step.as_str().to_owned(),
        dollars_enabled,
    };
    render_report(
        parsed.format,
        &response,
        next_cursor.as_deref(),
        usage_csv(&response),
        ReportKind::Usage,
    )
    .map_err(ApiError::Internal)
}

/// Reads bounded tenant costs at tenant prices including markup. App
/// credentials see their app; tenant admin credentials see every app in their
/// tenant. Raw cost, markup, idle cost and machine names are never included.
#[utoipa::path(
    get,
    path = "/v1/costs",
    operation_id = "getCosts",
    tag = "reporting",
    summary = "Read tenant costs",
    params(ReportQueryParams),
    responses((status = 200, description = "Cost report JSON or CSV", body = CostReportResponse))
)]
pub(crate) async fn get_costs(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(params): Query<ReportQueryParams>,
) -> Result<Response, ApiError> {
    let (tenant_id, app_id) = caller.reporting_scope()?;
    if !state.settings.dollars_enabled(true).await {
        return Err(ApiError::DollarAmountsDisabled);
    }
    let parsed = parse_report(params, tenant_id, app_id, ReportKind::Costs)?;
    let page = state.store.cost_report(&parsed.query).await?;
    let rows = page
        .rows
        .into_iter()
        .map(cost_row_response)
        .collect::<Vec<_>>();
    let next_cursor = page
        .next
        .map(|keys| encode_cursor(&parsed.fingerprint, &keys))
        .transpose()
        .map_err(ApiError::Internal)?;
    let response = CostReportResponse {
        rows,
        next_cursor: next_cursor.clone(),
        group_by: parsed
            .groups
            .iter()
            .map(|group| group.as_str().to_owned())
            .collect(),
        step: parsed.step.as_str().to_owned(),
        dollars_enabled: true,
    };
    render_report(
        parsed.format,
        &response,
        next_cursor.as_deref(),
        costs_csv(&response),
        ReportKind::Costs,
    )
    .map_err(ApiError::Internal)
}

/// Reads finality, tenant price including markup, and append-only adjustments
/// for one recording in the caller's scope.
#[utoipa::path(
    get,
    path = "/v1/recordings/{recording_id}/cost",
    operation_id = "getRecordingCost",
    tag = "reporting",
    summary = "Read a recording's cost and finality",
    params(("recording_id" = Uuid, Path)),
    responses((status = 200, description = "Recording cost", body = RecordingCostResponse))
)]
pub(crate) async fn get_recording_cost(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(recording_id): Path<Uuid>,
) -> Result<Json<RecordingCostResponse>, ApiError> {
    let (tenant_id, app_id) = caller.reporting_scope()?;
    if !state.settings.dollars_enabled(true).await {
        return Err(ApiError::DollarAmountsDisabled);
    }
    let Some(cost) = state
        .store
        .recording_cost(tenant_id, app_id, recording_id)
        .await?
    else {
        return Err(ApiError::NotFound("recording not found".into()));
    };
    Ok(Json(recording_cost_response(cost)))
}

fn parse_report(
    params: ReportQueryParams,
    tenant_id: sap_domain::TenantId,
    scope_app_id: Option<sap_domain::AppId>,
    kind: ReportKind,
) -> Result<ParsedReport, ApiError> {
    let from = validate_time("from", params.from)?;
    let to = validate_time("to", params.to)?;
    validate_time_order("from", from.as_deref(), "to", to.as_deref())?;
    let recorded_from = validate_time("recorded_from", params.recorded_from)?;
    let recorded_to = validate_time("recorded_to", params.recorded_to)?;
    validate_time_order(
        "recorded_from",
        recorded_from.as_deref(),
        "recorded_to",
        recorded_to.as_deref(),
    )?;
    let step = params
        .step
        .as_deref()
        .map(|value| {
            ReportStep::parse(value)
                .ok_or_else(|| ApiError::BadRequest("step must be hour, day or month".into()))
        })
        .transpose()?
        .unwrap_or(ReportStep::Day);
    let groups = parse_groups(params.group_by.as_deref())?;
    let limits = params.limit.unwrap_or(DEFAULT_LIMIT);
    if limits == 0 || limits > MAX_LIMIT {
        return Err(ApiError::BadRequest(format!(
            "limit must be between 1 and {MAX_LIMIT}"
        )));
    }
    let format = match params
        .format
        .as_deref()
        .unwrap_or("json")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "json" => ReportFormat::Json,
        "csv" => ReportFormat::Csv,
        _ => return Err(ApiError::BadRequest("format must be json or csv".into())),
    };
    let app_id = match (scope_app_id, params.app_id) {
        (Some(scope_app), Some(requested)) if requested != scope_app.0 => {
            return Err(ApiError::Forbidden);
        }
        (Some(scope_app), _) => Some(scope_app),
        (None, requested) => requested.map(sap_domain::AppId),
    };
    let resource_type = params
        .resource_type
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    if let Some(resource_type) = &resource_type {
        if resource_type.chars().count() > 64 {
            return Err(ApiError::BadRequest("resource_type is too long".into()));
        }
        if !valid_report_resource_type(resource_type) {
            return Err(ApiError::BadRequest(format!(
                "unknown resource_type '{resource_type}'"
            )));
        }
    }
    let operation = params
        .operation
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    if let Some(operation) = &operation
        && operation.chars().count() > 128
    {
        return Err(ApiError::BadRequest("operation is too long".into()));
    }
    let user_reference = params
        .user_reference
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    if let Some(user_reference) = &user_reference
        && user_reference.chars().count() > 512
    {
        return Err(ApiError::BadRequest(
            "user_reference must contain 1 to 512 characters".into(),
        ));
    }
    let adjustments_only = params.adjustments_only.unwrap_or(false);
    let fingerprint = report_fingerprint(
        kind,
        tenant_id,
        scope_app_id,
        app_id,
        from.as_deref(),
        to.as_deref(),
        recorded_from.as_deref(),
        recorded_to.as_deref(),
        params.user_id,
        user_reference.as_deref(),
        params.recording_id,
        resource_type.as_deref(),
        operation.as_deref(),
        adjustments_only,
        step,
        &groups,
    );
    let after = params
        .cursor
        .as_deref()
        .map(|cursor| decode_cursor(cursor, &fingerprint, groups.len()))
        .transpose()?;
    Ok(ParsedReport {
        query: ReportQuery {
            tenant_id,
            app_id,
            from,
            to,
            recorded_from,
            recorded_to,
            user_id: params.user_id,
            user_reference,
            recording_id: params.recording_id,
            resource_type,
            operation,
            adjustments_only,
            step,
            group_by: groups.clone(),
            after,
            limit: limits,
        },
        fingerprint,
        groups,
        step,
        format,
    })
}

fn parse_groups(value: Option<&str>) -> Result<Vec<ReportGroup>, ApiError> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(vec![ReportGroup::Time]);
    };
    let mut groups = Vec::new();
    for token in value.split(',') {
        let token = token.trim();
        if token.is_empty() {
            return Err(ApiError::BadRequest(
                "group_by must not contain empty grouping keys".into(),
            ));
        }
        let group = ReportGroup::parse(token)
            .ok_or_else(|| ApiError::BadRequest(format!("unknown group_by key '{token}'")))?;
        if !groups.contains(&group) {
            groups.push(group);
        }
    }
    Ok(canonical_groups(&groups))
}

fn validate_time(name: &str, value: Option<String>) -> Result<Option<String>, ApiError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(ApiError::BadRequest(format!(
            "{name} must be an RFC 3339 time"
        )));
    }
    chrono::DateTime::parse_from_rfc3339(trimmed)
        .map_err(|_| ApiError::BadRequest(format!("{name} must be an RFC 3339 time")))?;
    Ok(Some(trimmed.to_owned()))
}

fn validate_time_order(
    first_name: &str,
    first: Option<&str>,
    second_name: &str,
    second: Option<&str>,
) -> Result<(), ApiError> {
    if let (Some(first), Some(second)) = (first, second) {
        let first = chrono::DateTime::parse_from_rfc3339(first)
            .map_err(|_| ApiError::BadRequest(format!("{first_name} must be an RFC 3339 time")))?;
        let second = chrono::DateTime::parse_from_rfc3339(second)
            .map_err(|_| ApiError::BadRequest(format!("{second_name} must be an RFC 3339 time")))?;
        if first >= second {
            return Err(ApiError::BadRequest(format!(
                "{first_name} must be before {second_name}"
            )));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn report_fingerprint(
    kind: ReportKind,
    tenant_id: sap_domain::TenantId,
    scope_app_id: Option<sap_domain::AppId>,
    app_id: Option<sap_domain::AppId>,
    from: Option<&str>,
    to: Option<&str>,
    recorded_from: Option<&str>,
    recorded_to: Option<&str>,
    user_id: Option<Uuid>,
    user_reference: Option<&str>,
    recording_id: Option<Uuid>,
    resource_type: Option<&str>,
    operation: Option<&str>,
    adjustments_only: bool,
    step: ReportStep,
    groups: &[ReportGroup],
) -> String {
    serde_json::json!({
        "kind": kind.as_str(),
        "tenant_id": tenant_id.0.to_string(),
        "scope_app_id": scope_app_id.map(|app| app.0.to_string()),
        "app_id": app_id.map(|app| app.0.to_string()),
        "from": from,
        "to": to,
        "recorded_from": recorded_from,
        "recorded_to": recorded_to,
        "user_id": user_id.map(|id| id.to_string()),
        "user_reference": user_reference,
        "recording_id": recording_id.map(|id| id.to_string()),
        "resource_type": resource_type,
        "operation": operation,
        "adjustments_only": adjustments_only,
        "step": step.as_str(),
        "group_by": groups.iter().map(|group| group.as_str()).collect::<Vec<_>>(),
    })
    .to_string()
}

fn encode_cursor(fingerprint: &str, keys: &[String]) -> Result<String, String> {
    let payload = serde_json::json!({"v": 1, "f": fingerprint, "k": keys});
    let bytes = serde_json::to_vec(&payload).map_err(|error| error.to_string())?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

fn decode_cursor(
    cursor: &str,
    fingerprint: &str,
    expected_keys: usize,
) -> Result<Vec<String>, ApiError> {
    if cursor.is_empty() || cursor.len() > 4096 {
        return Err(ApiError::BadRequest("invalid cursor".into()));
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(cursor)
        .map_err(|_| ApiError::BadRequest("invalid cursor".into()))?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|_| ApiError::BadRequest("invalid cursor".into()))?;
    let version = value.get("v").and_then(serde_json::Value::as_u64);
    let cursor_fingerprint = value.get("f").and_then(serde_json::Value::as_str);
    let keys = value.get("k").and_then(serde_json::Value::as_array);
    if version != Some(1) || cursor_fingerprint != Some(fingerprint) {
        return Err(ApiError::BadRequest(
            "cursor does not match this query".into(),
        ));
    }
    let Some(keys) = keys else {
        return Err(ApiError::BadRequest("invalid cursor".into()));
    };
    if keys.len() != expected_keys {
        return Err(ApiError::BadRequest(
            "cursor does not match this query".into(),
        ));
    }
    keys.iter()
        .map(|key| {
            key.as_str()
                .filter(|key| key.len() <= 512)
                .map(str::to_owned)
                .ok_or_else(|| ApiError::BadRequest("invalid cursor".into()))
        })
        .collect()
}

fn usage_row_response(row: StoreUsageRow) -> UsageReportRow {
    UsageReportRow {
        bucket_start: row.bucket_start,
        app_id: row.app_id,
        user_id: row.user_id,
        user_reference: row.user_reference,
        recording_id: row.recording_id,
        resource_type: row.resource_type,
        quantity: row.quantity,
        adjustment_quantity: row.adjustment_quantity,
        adjustments_count: row.adjustments_count,
        estimated: row.estimated,
        latest_recorded_at: row.latest_recorded_at,
    }
}

fn cost_row_response(row: StoreCostRow) -> CostReportRow {
    CostReportRow {
        bucket_start: row.bucket_start,
        app_id: row.app_id,
        user_id: row.user_id,
        user_reference: row.user_reference,
        recording_id: row.recording_id,
        resource_type: row.resource_type,
        quantity: decimal_text(row.quantity),
        amount_usd: decimal_text(row.amount_usd),
        adjustments_usd: decimal_text(row.adjustments_usd),
        adjustments_count: row.adjustments_count,
        provisional: row.provisional,
        unpriced: row.unpriced,
        latest_recorded_at: row.latest_recorded_at,
    }
}

fn recording_cost_response(cost: StoreRecordingCost) -> RecordingCostResponse {
    let status = match cost.status {
        StoreRecordingCostStatus::Provisional => RecordingCostStatus::Provisional,
        StoreRecordingCostStatus::Final => RecordingCostStatus::Final,
        StoreRecordingCostStatus::Adjusted => RecordingCostStatus::Adjusted,
    };
    RecordingCostResponse {
        recording_id: cost.recording_id,
        status,
        currency: "USD".into(),
        amount_usd: decimal_text(cost.amount_usd),
        original_amount_usd: decimal_text(cost.original_amount_usd),
        adjustment_amount_usd: decimal_text(cost.adjustment_amount_usd),
        unpriced: cost.unpriced,
        adjustments: cost
            .adjustments
            .into_iter()
            .map(|adjustment| RecordingCostAdjustment {
                occurred_at: adjustment.occurred_at,
                recorded_at: adjustment.recorded_at,
                amount_usd: decimal_text(adjustment.amount_usd),
                reason: adjustment.reason,
                resource_type: adjustment.resource_type,
            })
            .collect(),
        latest_recorded_at: cost.latest_recorded_at,
    }
}

fn decimal_text(value: Decimal) -> String {
    let normalized = value.normalize();
    if normalized.is_zero() {
        "0".into()
    } else {
        normalized.to_string()
    }
}

fn render_report<T: Serialize>(
    format: ReportFormat,
    response: &T,
    next_cursor: Option<&str>,
    csv: String,
    kind: ReportKind,
) -> Result<Response, String> {
    match format {
        ReportFormat::Json => Ok(Json(response).into_response()),
        ReportFormat::Csv => {
            let mut builder = Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/csv; charset=utf-8")
                .header(
                    header::CONTENT_DISPOSITION,
                    format!(
                        "attachment; filename=\"sap-{}.csv\"",
                        match kind {
                            ReportKind::Usage => "usage",
                            ReportKind::Costs => "costs",
                        }
                    ),
                );
            if let Some(cursor) = next_cursor {
                let value = HeaderValue::from_str(cursor).map_err(|error| error.to_string())?;
                builder = builder.header("x-sap-next-cursor", value);
            }
            builder
                .body(axum::body::Body::from(csv))
                .map_err(|error| error.to_string())
        }
    }
}

fn usage_csv(response: &UsageReportResponse) -> String {
    let mut out = String::from(
        "bucket_start,app_id,user_id,user_reference,recording_id,resource_type,quantity,adjustment_quantity,adjustments_count,estimated,latest_recorded_at\n",
    );
    for row in &response.rows {
        let user_reference = csv_safe_text(row.user_reference.as_deref().unwrap_or_default());
        out.push_str(&csv_line(&[
            row.bucket_start.as_deref().unwrap_or_default(),
            &row.app_id
                .map(|value| value.to_string())
                .unwrap_or_default(),
            &row.user_id
                .map(|value| value.to_string())
                .unwrap_or_default(),
            &user_reference,
            &row.recording_id
                .map(|value| value.to_string())
                .unwrap_or_default(),
            row.resource_type.as_deref().unwrap_or_default(),
            &row.quantity.to_string(),
            &row.adjustment_quantity.to_string(),
            &row.adjustments_count.to_string(),
            if row.estimated { "true" } else { "false" },
            row.latest_recorded_at.as_deref().unwrap_or_default(),
        ]));
    }
    out
}

fn costs_csv(response: &CostReportResponse) -> String {
    let mut out = String::from(
        "bucket_start,app_id,user_id,user_reference,recording_id,resource_type,quantity,amount_usd,adjustments_usd,adjustments_count,provisional,unpriced,latest_recorded_at\n",
    );
    for row in &response.rows {
        let user_reference = csv_safe_text(row.user_reference.as_deref().unwrap_or_default());
        out.push_str(&csv_line(&[
            row.bucket_start.as_deref().unwrap_or_default(),
            &row.app_id
                .map(|value| value.to_string())
                .unwrap_or_default(),
            &row.user_id
                .map(|value| value.to_string())
                .unwrap_or_default(),
            &user_reference,
            &row.recording_id
                .map(|value| value.to_string())
                .unwrap_or_default(),
            row.resource_type.as_deref().unwrap_or_default(),
            &row.quantity,
            &row.amount_usd,
            &row.adjustments_usd,
            &row.adjustments_count.to_string(),
            if row.provisional { "true" } else { "false" },
            if row.unpriced { "true" } else { "false" },
            row.latest_recorded_at.as_deref().unwrap_or_default(),
        ]));
    }
    out
}

fn csv_line(fields: &[&str]) -> String {
    let mut line = fields
        .iter()
        .map(|field| csv_field(field))
        .collect::<Vec<_>>()
        .join(",");
    line.push('\n');
    line
}

fn csv_safe_text(value: &str) -> String {
    if value.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{value}")
    } else {
        value.to_owned()
    }
}

fn csv_field(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

pub(crate) fn valid_report_resource_type(value: &str) -> bool {
    sap_store::Store::valid_report_resource_type(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_round_trips_and_rejects_mismatched_queries() {
        let cursor = encode_cursor("fingerprint", &["2026-01-01T00:00:00Z".into()]).unwrap();
        assert_eq!(
            decode_cursor(&cursor, "fingerprint", 1).unwrap(),
            vec!["2026-01-01T00:00:00Z".to_owned()]
        );
        assert!(decode_cursor(&cursor, "other", 1).is_err());
        assert!(decode_cursor(&cursor, "fingerprint", 2).is_err());
        assert!(decode_cursor("not-base64", "fingerprint", 1).is_err());
    }

    #[test]
    fn csv_fields_escape_quotes_commas_and_newlines() {
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("a\"b"), "\"a\"\"b\"");
        assert_eq!(csv_field("a\nb"), "\"a\nb\"");
    }

    #[test]
    fn accepts_only_known_resource_types() {
        assert!(valid_report_resource_type("gpu_seconds"));
        assert!(valid_report_resource_type("gpu"));
        assert!(!valid_report_resource_type("machine"));
    }
}
