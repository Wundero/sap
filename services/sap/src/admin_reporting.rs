//! Admin usage, cost, overhead, machine and performance reporting endpoints.

use axum::Json;
use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use chrono::{DateTime, Duration, Utc};
use sap_domain::{AppId, RecordingId, TenantId};
use sap_store::{
    AdminCostFilter, AdminCostGroup, AdminCostRow, AdminCostTotals, AdminMachineCostFilter,
    AdminMachineCostRow, AdminOverheadFilter, AdminOverheadRow, AdminPerformanceData,
    AdminPerformanceFilter, AdminPerformanceSeries, AdminReportCursor, AdminReportStep,
    AdminUsageFilter, AdminUsageGroup, AdminUsageRow,
};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{AdminAccess, AuthCaller, Caller};
use crate::wire::{
    AdminCostReport, AdminCostRow as WireCostRow, AdminMachineCostReport,
    AdminMachineCostRow as WireMachineCostRow, AdminOverheadReport,
    AdminOverheadRow as WireOverheadRow, AdminPerformanceCapacity, AdminPerformanceErrorRow,
    AdminPerformanceLatencyRow, AdminPerformanceMachine, AdminPerformanceQueueDepth,
    AdminPerformanceReport, AdminPerformanceThroughputRow, AdminReportIndicators, AdminUsageReport,
    AdminUsageRow as WireUsageRow,
};

const DEFAULT_LIMIT: i64 = 100;
const MAX_LIMIT: i64 = 500;
const CSV_LIMIT: i64 = 100_000;

fn require_admin(caller: &Caller, access: AdminAccess) -> Result<(), ApiError> {
    caller.require_admin(access).map_err(Into::into)
}

fn page_limit(limit: Option<i64>, max: i64) -> Result<i64, ApiError> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=max).contains(&limit) {
        return Err(ApiError::BadRequest(format!(
            "limit must be between 1 and {max}"
        )));
    }
    Ok(limit)
}

fn validate_timestamp(value: Option<&str>, name: &str) -> Result<(), ApiError> {
    if let Some(value) = value
        && DateTime::parse_from_rfc3339(value).is_err()
    {
        return Err(ApiError::BadRequest(format!("invalid {name} timestamp")));
    }
    Ok(())
}

fn validate_window(from: Option<&str>, to: Option<&str>) -> Result<(), ApiError> {
    validate_timestamp(from, "from")?;
    validate_timestamp(to, "to")?;
    if let (Some(from), Some(to)) = (from, to) {
        let from = DateTime::parse_from_rfc3339(from)
            .map_err(|_| ApiError::BadRequest("invalid from timestamp".into()))?;
        let to = DateTime::parse_from_rfc3339(to)
            .map_err(|_| ApiError::BadRequest("invalid to timestamp".into()))?;
        if from > to {
            return Err(ApiError::BadRequest("from must not be after to".into()));
        }
    }
    Ok(())
}

fn parse_csv(format: Option<&str>) -> Result<bool, ApiError> {
    match format.unwrap_or("json") {
        "json" => Ok(false),
        "csv" => Ok(true),
        _ => Err(ApiError::BadRequest("format must be json or csv".into())),
    }
}

fn encode_cursor(cursor: &AdminReportCursor) -> Result<String, ApiError> {
    let bytes = serde_json::to_vec(cursor)
        .map_err(|_| ApiError::Internal("failed to encode report cursor".into()))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

fn decode_cursor(cursor: Option<&str>) -> Result<Option<AdminReportCursor>, ApiError> {
    let Some(cursor) = cursor else {
        return Ok(None);
    };
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(cursor)
        .map_err(|_| ApiError::BadRequest("invalid cursor".into()))?;
    let decoded: AdminReportCursor = serde_json::from_slice(&bytes)
        .map_err(|_| ApiError::BadRequest("invalid cursor".into()))?;
    if let Some(timestamp) = decoded.timestamp.as_deref()
        && DateTime::parse_from_rfc3339(timestamp).is_err()
    {
        return Err(ApiError::BadRequest("invalid cursor".into()));
    }
    Ok(Some(decoded))
}

fn parse_usage_groups(values: &[String]) -> Result<Vec<AdminUsageGroup>, ApiError> {
    let mut groups = Vec::new();
    for value in values {
        for entry in value.split(',') {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            let group = AdminUsageGroup::parse(entry)
                .ok_or_else(|| ApiError::BadRequest(format!("unknown group_by '{entry}'")))?;
            if !groups.contains(&group) {
                groups.push(group);
            }
        }
    }
    Ok(groups)
}

fn parse_cost_groups(values: &[String]) -> Result<Vec<AdminCostGroup>, ApiError> {
    let mut groups = Vec::new();
    for value in values {
        for entry in value.split(',') {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            let group = AdminCostGroup::parse(entry)
                .ok_or_else(|| ApiError::BadRequest(format!("unknown group_by '{entry}'")))?;
            if !groups.contains(&group) {
                groups.push(group);
            }
        }
    }
    Ok(groups)
}

fn window_is_open(to: Option<&str>) -> bool {
    let Some(to) = to else {
        return true;
    };
    DateTime::parse_from_rfc3339(to)
        .is_ok_and(|parsed| parsed.with_timezone(&Utc) > Utc::now() - Duration::minutes(5))
}

fn deserialize_string_list<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct StringListVisitor;

    impl<'de> serde::de::Visitor<'de> for StringListVisitor {
        type Value = Vec<String>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a string or list of strings")
        }

        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(vec![value.to_owned()])
        }

        fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(vec![value])
        }

        fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            let mut values = Vec::new();
            while let Some(value) = sequence.next_element::<String>()? {
                values.push(value);
            }
            Ok(values)
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(Vec::new())
        }

        fn visit_none<E>(self) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(Vec::new())
        }
    }

    deserializer.deserialize_any(StringListVisitor)
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct AdminReportQuery {
    /// Inclusive bucket start timestamp (RFC 3339).
    #[serde(default)]
    from: Option<String>,
    /// Exclusive bucket start timestamp (RFC 3339).
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    tenant_id: Option<Uuid>,
    #[serde(default)]
    app_id: Option<Uuid>,
    /// Internal sap user id.
    #[serde(default)]
    user_id: Option<Uuid>,
    #[serde(default)]
    recording_id: Option<Uuid>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    machine: Option<String>,
    #[serde(default)]
    resource_type: Option<String>,
    /// Comma-separated or repeated grouping dimensions.
    #[serde(default, deserialize_with = "deserialize_string_list")]
    group_by: Vec<String>,
    /// Time bucket step: hour, day or month.
    #[serde(default)]
    step: Option<String>,
    /// Stable cursor from the previous page.
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
    /// Response format: json (default) or csv.
    #[serde(default)]
    format: Option<String>,
}

fn usage_indicators(estimated: bool, to: Option<&str>) -> AdminReportIndicators {
    AdminReportIndicators {
        estimated,
        unpriced: false,
        settling: window_is_open(to),
        unpriced_records: 0,
        provisional_records: 0,
        estimated_records: 0,
    }
}

fn cost_indicators(totals: &AdminCostTotals, to: Option<&str>) -> AdminReportIndicators {
    AdminReportIndicators {
        estimated: totals.estimated_records > 0,
        unpriced: totals.unpriced_records > 0,
        settling: totals.provisional_records > 0 || window_is_open(to),
        unpriced_records: totals.unpriced_records,
        provisional_records: totals.provisional_records,
        estimated_records: totals.estimated_records,
    }
}

fn optional_string(value: Option<Uuid>) -> String {
    value.map_or_else(String::new, |value| value.to_string())
}

fn usage_cursor_values(groups: &[AdminUsageGroup], row: &AdminUsageRow) -> Vec<String> {
    let mut fields: Vec<&str> = Vec::new();
    for group in groups {
        let field = group.field();
        if !fields.contains(&field) && !matches!(field, "operation" | "dimension") {
            fields.push(field);
        }
    }
    for inherent in ["operation", "dimension", "billable", "overhead_cause"] {
        if !fields.contains(&inherent) {
            fields.push(inherent);
        }
    }
    fields
        .into_iter()
        .map(|field| match field {
            "tenant_id" => optional_string(row.tenant_id.map(|id| id.0)),
            "app_id" => optional_string(row.app_id.map(|id| id.0)),
            "user_id" => optional_string(row.app_user_id),
            "recording_id" => optional_string(row.recording_id.map(|id| id.0)),
            "model" => row.model.clone().unwrap_or_default(),
            "machine" => row.machine.clone().unwrap_or_default(),
            "resource_type" => row.resource_kind.clone().unwrap_or_default(),
            "operation" => row.operation.clone(),
            "dimension" => row.dimension.clone(),
            "billable" => row.billable.to_string(),
            "overhead_cause" => row.overhead_cause.clone().unwrap_or_default(),
            _ => String::new(),
        })
        .collect()
}

fn cost_cursor_values(groups: &[AdminCostGroup], row: &AdminCostRow) -> Vec<String> {
    let mut fields: Vec<&str> = Vec::new();
    for group in groups {
        let field = group.field();
        if !fields.contains(&field) {
            fields.push(field);
        }
    }
    fields
        .into_iter()
        .map(|field| match field {
            "tenant_id" => optional_string(row.tenant_id.map(|id| id.0)),
            "app_id" => optional_string(row.app_id.map(|id| id.0)),
            "user_id" => optional_string(row.app_user_id),
            "recording_id" => optional_string(row.recording_id.map(|id| id.0)),
            "model" => row.model.clone().unwrap_or_default(),
            "machine" => row.machine.clone().unwrap_or_default(),
            "resource_type" => row.resource_kind.clone().unwrap_or_default(),
            "category" => row.category.clone().unwrap_or_default(),
            "billing_class" => row.billing_class.clone().unwrap_or_default(),
            "overhead_cause" => row.overhead_cause.clone().unwrap_or_default(),
            "operation" => row.operation.clone().unwrap_or_default(),
            "dimension" => row.dimension.clone().unwrap_or_default(),
            _ => String::new(),
        })
        .collect()
}

fn csv_field(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

fn csv_response(filename: &str, header: &[&str], rows: Vec<Vec<String>>) -> Response {
    let mut output = String::new();
    output.push_str(
        &header
            .iter()
            .map(|field| csv_field(field))
            .collect::<Vec<_>>()
            .join(","),
    );
    output.push('\n');
    for row in rows {
        output.push_str(
            &row.iter()
                .map(|field| csv_field(field))
                .collect::<Vec<_>>()
                .join(","),
        );
        output.push('\n');
    }
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/csv; charset=utf-8")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        )
        .body(Body::from(output))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn wire_usage_row(row: AdminUsageRow) -> WireUsageRow {
    WireUsageRow {
        bucket_start: row.bucket_start,
        tenant_id: row.tenant_id.map(|id| id.0),
        app_id: row.app_id.map(|id| id.0),
        user_id: row.app_user_id,
        recording_id: row.recording_id.map(|id| id.0),
        model: row.model,
        machine: row.machine,
        resource_type: row.resource_kind,
        operation: row.operation,
        dimension: row.dimension,
        billable: row.billable,
        overhead_cause: row.overhead_cause,
        amount: row.amount,
        measured_amount: row.measured_amount,
        estimated_amount: row.estimated_amount,
        record_count: row.record_count,
        estimated: row.estimated,
    }
}

fn wire_cost_row(row: AdminCostRow) -> WireCostRow {
    WireCostRow {
        bucket_start: row.bucket_start,
        tenant_id: row.tenant_id.map(|id| id.0),
        app_id: row.app_id.map(|id| id.0),
        user_id: row.app_user_id,
        recording_id: row.recording_id.map(|id| id.0),
        model: row.model,
        machine: row.machine,
        resource_type: row.resource_kind,
        category: row.category,
        billing_class: row.billing_class,
        overhead_cause: row.overhead_cause,
        operation: row.operation,
        dimension: row.dimension,
        raw_cost_usd: row.raw_cost_usd,
        markup_usd: row.markup_usd,
        tenant_price_usd: row.tenant_price_usd,
        attributed_raw_cost_usd: row.attributed_raw_cost_usd,
        overhead_raw_cost_usd: row.overhead_raw_cost_usd,
        idle_raw_cost_usd: row.idle_raw_cost_usd,
        record_count: row.record_count,
        unpriced_records: row.unpriced_records,
        provisional_records: row.provisional_records,
        estimated_records: row.estimated_records,
        estimated: row.estimated_records > 0,
        unpriced: row.unpriced_records > 0,
        settling: row.provisional_records > 0,
    }
}

fn wire_totals(totals: &AdminCostTotals) -> crate::wire::AdminCostTotals {
    crate::wire::AdminCostTotals {
        raw_cost_usd: totals.raw_cost_usd.clone(),
        markup_usd: totals.markup_usd.clone(),
        tenant_price_usd: totals.tenant_price_usd.clone(),
        attributed_raw_cost_usd: totals.attributed_raw_cost_usd.clone(),
        overhead_raw_cost_usd: totals.overhead_raw_cost_usd.clone(),
        idle_raw_cost_usd: totals.idle_raw_cost_usd.clone(),
        record_count: totals.record_count,
        unpriced_records: totals.unpriced_records,
        provisional_records: totals.provisional_records,
        estimated_records: totals.estimated_records,
    }
}

fn wire_machine_row(row: AdminMachineCostRow) -> WireMachineCostRow {
    WireMachineCostRow {
        machine: row.machine,
        attributed_seconds: row.attributed_seconds,
        idle_seconds: row.idle_seconds,
        uptime_seconds: row.uptime_seconds,
        utilization: row.utilization,
        raw_cost_usd: row.raw_cost_usd,
        markup_usd: row.markup_usd,
        tenant_price_usd: row.tenant_price_usd,
        attributed_raw_cost_usd: row.attributed_raw_cost_usd,
        overhead_raw_cost_usd: row.overhead_raw_cost_usd,
        idle_raw_cost_usd: row.idle_raw_cost_usd,
        record_count: row.record_count,
        unpriced_records: row.unpriced_records,
        provisional_records: row.provisional_records,
        estimated_records: row.estimated_records,
        estimated: row.estimated_records > 0,
        unpriced: row.unpriced_records > 0,
        settling: row.provisional_records > 0,
    }
}

fn wire_overhead_row(row: AdminOverheadRow) -> WireOverheadRow {
    WireOverheadRow {
        cause: row.cause,
        tenant_id: row.tenant_id.map(|id| id.0),
        raw_cost_usd: row.raw_cost_usd,
        markup_usd: row.markup_usd,
        tenant_price_usd: row.tenant_price_usd,
        record_count: row.record_count,
        unpriced_records: row.unpriced_records,
        provisional_records: row.provisional_records,
        estimated_records: row.estimated_records,
        estimated: row.estimated_records > 0,
        unpriced: row.unpriced_records > 0,
        settling: row.provisional_records > 0,
    }
}

#[utoipa::path(
    get,
    path = "/v1/admin/usage",
    operation_id = "listAdminUsage",
    tag = "admin",
    summary = "Aggregate usage across tenants with filters, steps, cursors and CSV",
    params(AdminReportQuery),
    responses((status = 200, description = "Successful response", body = AdminUsageReport))
)]
pub(crate) async fn list_admin_usage(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<AdminReportQuery>,
) -> Result<Response, ApiError> {
    require_admin(&caller, AdminAccess::BillingRead)?;
    validate_window(query.from.as_deref(), query.to.as_deref())?;
    let csv = parse_csv(query.format.as_deref())?;
    let groups = parse_usage_groups(&query.group_by)?;
    let step = query
        .step
        .as_deref()
        .map_or(Ok(AdminReportStep::Day), |value| {
            AdminReportStep::parse(value)
                .ok_or_else(|| ApiError::BadRequest("step must be hour, day or month".into()))
        })?;
    let limit = page_limit(query.limit, MAX_LIMIT)?;
    let cursor = decode_cursor(query.cursor.as_deref())?;
    let filter = AdminUsageFilter {
        from: query.from.clone(),
        to: query.to.clone(),
        tenant_id: query.tenant_id.map(TenantId),
        app_id: query.app_id.map(AppId),
        app_user_id: query.user_id,
        recording_id: query.recording_id.map(RecordingId),
        model: query.model.clone(),
        machine: query.machine.clone(),
        resource_kind: query.resource_type.clone(),
        groups: groups.clone(),
        step,
        cursor: if csv { None } else { cursor },
        limit: if csv { CSV_LIMIT } else { limit },
    };
    let rows = state.store.list_admin_usage(&filter).await?;
    let indicators_store = state.store.admin_usage_indicators(&filter).await?;
    let indicators = usage_indicators(indicators_store.estimated, query.to.as_deref());
    let (rows, next_cursor) = if csv {
        if rows.len() as i64 > CSV_LIMIT {
            return Err(ApiError::BadRequest(
                "CSV export exceeds 100000 rows; narrow the range".into(),
            ));
        }
        (rows, None)
    } else {
        let has_more = rows.len() > usize::try_from(limit).unwrap_or(100);
        let mut rows = rows;
        if has_more {
            rows.truncate(usize::try_from(limit).unwrap_or(100));
        }
        let next = if has_more {
            rows.last()
                .map(|row| {
                    encode_cursor(&AdminReportCursor {
                        timestamp: Some(row.bucket_start.clone()),
                        values: usage_cursor_values(&groups, row),
                    })
                })
                .transpose()?
        } else {
            None
        };
        (rows, next)
    };
    if csv {
        let header = [
            "bucket_start",
            "tenant_id",
            "app_id",
            "user_id",
            "recording_id",
            "model",
            "machine",
            "resource_type",
            "operation",
            "dimension",
            "billable",
            "overhead_cause",
            "amount",
            "measured_amount",
            "estimated_amount",
            "record_count",
            "estimated",
        ];
        let csv_rows = rows
            .iter()
            .map(|row| {
                vec![
                    row.bucket_start.clone(),
                    optional_string(row.tenant_id.map(|id| id.0)),
                    optional_string(row.app_id.map(|id| id.0)),
                    optional_string(row.app_user_id),
                    optional_string(row.recording_id.map(|id| id.0)),
                    row.model.clone().unwrap_or_default(),
                    row.machine.clone().unwrap_or_default(),
                    row.resource_kind.clone().unwrap_or_default(),
                    row.operation.clone(),
                    row.dimension.clone(),
                    row.billable.to_string(),
                    row.overhead_cause.clone().unwrap_or_default(),
                    row.amount.to_string(),
                    row.measured_amount.to_string(),
                    row.estimated_amount.to_string(),
                    row.record_count.to_string(),
                    row.estimated.to_string(),
                ]
            })
            .collect();
        return Ok(csv_response("admin-usage.csv", &header, csv_rows));
    }
    let report = AdminUsageReport {
        from: query.from,
        to: query.to,
        step: step.as_str().to_owned(),
        group_by: groups
            .iter()
            .map(|group| group.field().to_owned())
            .collect(),
        rows: rows.into_iter().map(wire_usage_row).collect(),
        next_cursor,
        indicators,
    };
    Ok(Json(report).into_response())
}

#[utoipa::path(
    get,
    path = "/v1/admin/costs",
    operation_id = "listAdminCosts",
    tag = "admin",
    summary = "Aggregate costs across tenants with raw, markup and tenant price split",
    params(AdminReportQuery),
    responses((status = 200, description = "Successful response", body = AdminCostReport))
)]
pub(crate) async fn list_admin_costs(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<AdminReportQuery>,
) -> Result<Response, ApiError> {
    require_admin(&caller, AdminAccess::BillingRead)?;
    validate_window(query.from.as_deref(), query.to.as_deref())?;
    let csv = parse_csv(query.format.as_deref())?;
    let groups = parse_cost_groups(&query.group_by)?;
    let step = query
        .step
        .as_deref()
        .map_or(Ok(AdminReportStep::Day), |value| {
            AdminReportStep::parse(value)
                .ok_or_else(|| ApiError::BadRequest("step must be hour, day or month".into()))
        })?;
    let limit = page_limit(query.limit, MAX_LIMIT)?;
    let cursor = decode_cursor(query.cursor.as_deref())?;
    let filter = AdminCostFilter {
        from: query.from.clone(),
        to: query.to.clone(),
        tenant_id: query.tenant_id.map(TenantId),
        app_id: query.app_id.map(AppId),
        app_user_id: query.user_id,
        recording_id: query.recording_id.map(RecordingId),
        model: query.model.clone(),
        machine: query.machine.clone(),
        resource_kind: query.resource_type.clone(),
        groups: groups.clone(),
        step,
        cursor: if csv { None } else { cursor },
        limit: if csv { CSV_LIMIT } else { limit },
    };
    let rows = state.store.list_admin_costs(&filter).await?;
    let totals = state.store.admin_cost_totals(&filter).await?;
    let indicators = cost_indicators(&totals, query.to.as_deref());
    let (rows, next_cursor) = if csv {
        if rows.len() as i64 > CSV_LIMIT {
            return Err(ApiError::BadRequest(
                "CSV export exceeds 100000 rows; narrow the range".into(),
            ));
        }
        (rows, None)
    } else {
        let has_more = rows.len() > usize::try_from(limit).unwrap_or(100);
        let mut rows = rows;
        if has_more {
            rows.truncate(usize::try_from(limit).unwrap_or(100));
        }
        let next = if has_more {
            rows.last()
                .map(|row| {
                    encode_cursor(&AdminReportCursor {
                        timestamp: Some(row.bucket_start.clone()),
                        values: cost_cursor_values(&groups, row),
                    })
                })
                .transpose()?
        } else {
            None
        };
        (rows, next)
    };
    if csv {
        let header = [
            "bucket_start",
            "tenant_id",
            "app_id",
            "user_id",
            "recording_id",
            "model",
            "machine",
            "resource_type",
            "category",
            "billing_class",
            "overhead_cause",
            "operation",
            "dimension",
            "raw_cost_usd",
            "markup_usd",
            "tenant_price_usd",
            "attributed_raw_cost_usd",
            "overhead_raw_cost_usd",
            "idle_raw_cost_usd",
            "record_count",
            "unpriced_records",
            "provisional_records",
            "estimated_records",
            "estimated",
            "unpriced",
            "settling",
        ];
        let csv_rows = rows
            .iter()
            .map(|row| {
                vec![
                    row.bucket_start.clone(),
                    optional_string(row.tenant_id.map(|id| id.0)),
                    optional_string(row.app_id.map(|id| id.0)),
                    optional_string(row.app_user_id),
                    optional_string(row.recording_id.map(|id| id.0)),
                    row.model.clone().unwrap_or_default(),
                    row.machine.clone().unwrap_or_default(),
                    row.resource_kind.clone().unwrap_or_default(),
                    row.category.clone().unwrap_or_default(),
                    row.billing_class.clone().unwrap_or_default(),
                    row.overhead_cause.clone().unwrap_or_default(),
                    row.operation.clone().unwrap_or_default(),
                    row.dimension.clone().unwrap_or_default(),
                    row.raw_cost_usd.clone(),
                    row.markup_usd.clone(),
                    row.tenant_price_usd.clone(),
                    row.attributed_raw_cost_usd.clone(),
                    row.overhead_raw_cost_usd.clone(),
                    row.idle_raw_cost_usd.clone(),
                    row.record_count.to_string(),
                    row.unpriced_records.to_string(),
                    row.provisional_records.to_string(),
                    row.estimated_records.to_string(),
                    (row.estimated_records > 0).to_string(),
                    (row.unpriced_records > 0).to_string(),
                    (row.provisional_records > 0).to_string(),
                ]
            })
            .collect();
        return Ok(csv_response("admin-costs.csv", &header, csv_rows));
    }
    let report = AdminCostReport {
        from: query.from,
        to: query.to,
        step: step.as_str().to_owned(),
        group_by: groups
            .iter()
            .map(|group| group.field().to_owned())
            .collect(),
        rows: rows.into_iter().map(wire_cost_row).collect(),
        next_cursor,
        totals: wire_totals(&totals),
        indicators,
    };
    Ok(Json(report).into_response())
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct AdminMachineCostQuery {
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    machine: Option<String>,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    format: Option<String>,
}

#[utoipa::path(
    get,
    path = "/v1/admin/costs/machines",
    operation_id = "listAdminMachineCosts",
    tag = "admin",
    summary = "Report cost, use and idle time per machine",
    params(AdminMachineCostQuery),
    responses((status = 200, description = "Successful response", body = AdminMachineCostReport))
)]
pub(crate) async fn list_admin_machine_costs(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<AdminMachineCostQuery>,
) -> Result<Response, ApiError> {
    require_admin(&caller, AdminAccess::BillingRead)?;
    validate_window(query.from.as_deref(), query.to.as_deref())?;
    let csv = parse_csv(query.format.as_deref())?;
    let limit = page_limit(query.limit, MAX_LIMIT)?;
    let cursor = query.cursor.clone();
    if let Some(cursor) = cursor.as_deref()
        && cursor.is_empty()
    {
        return Err(ApiError::BadRequest("invalid cursor".into()));
    }
    let filter = AdminMachineCostFilter {
        from: query.from.clone(),
        to: query.to.clone(),
        machine: query.machine.clone(),
        cursor: if csv { None } else { cursor },
        limit: if csv { CSV_LIMIT } else { limit },
    };
    let rows = state.store.list_admin_machine_costs(&filter).await?;
    let totals = state.store.admin_machine_cost_totals(&filter).await?;
    let indicators = cost_indicators(&totals, query.to.as_deref());
    let (rows, next_cursor) = if csv {
        if rows.len() as i64 > CSV_LIMIT {
            return Err(ApiError::BadRequest(
                "CSV export exceeds 100000 rows; narrow the range".into(),
            ));
        }
        (rows, None)
    } else {
        let mut rows = rows;
        let has_more = rows.len() > usize::try_from(limit).unwrap_or(100);
        if has_more {
            rows.truncate(usize::try_from(limit).unwrap_or(100));
        }
        let next = if has_more {
            rows.last().map(|row| row.machine.clone())
        } else {
            None
        };
        (rows, next)
    };
    if csv {
        let header = [
            "machine",
            "attributed_seconds",
            "idle_seconds",
            "uptime_seconds",
            "utilization",
            "raw_cost_usd",
            "markup_usd",
            "tenant_price_usd",
            "attributed_raw_cost_usd",
            "overhead_raw_cost_usd",
            "idle_raw_cost_usd",
            "record_count",
            "unpriced_records",
            "provisional_records",
            "estimated_records",
            "estimated",
            "unpriced",
            "settling",
        ];
        let csv_rows = rows
            .iter()
            .map(|row| {
                vec![
                    row.machine.clone(),
                    row.attributed_seconds.to_string(),
                    row.idle_seconds.to_string(),
                    row.uptime_seconds.to_string(),
                    row.utilization.to_string(),
                    row.raw_cost_usd.clone(),
                    row.markup_usd.clone(),
                    row.tenant_price_usd.clone(),
                    row.attributed_raw_cost_usd.clone(),
                    row.overhead_raw_cost_usd.clone(),
                    row.idle_raw_cost_usd.clone(),
                    row.record_count.to_string(),
                    row.unpriced_records.to_string(),
                    row.provisional_records.to_string(),
                    row.estimated_records.to_string(),
                    (row.estimated_records > 0).to_string(),
                    (row.unpriced_records > 0).to_string(),
                    (row.provisional_records > 0).to_string(),
                ]
            })
            .collect();
        return Ok(csv_response("admin-machine-costs.csv", &header, csv_rows));
    }
    let report = AdminMachineCostReport {
        from: query.from,
        to: query.to,
        rows: rows.into_iter().map(wire_machine_row).collect(),
        next_cursor,
        totals: wire_totals(&totals),
        indicators,
    };
    Ok(Json(report).into_response())
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct AdminOverheadQuery {
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    tenant_id: Option<Uuid>,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    format: Option<String>,
}

#[utoipa::path(
    get,
    path = "/v1/admin/costs/overhead",
    operation_id = "listAdminOverheadCosts",
    tag = "admin",
    summary = "Report deployment overhead and idle cost by cause and tenant",
    params(AdminOverheadQuery),
    responses((status = 200, description = "Successful response", body = AdminOverheadReport))
)]
pub(crate) async fn list_admin_overhead(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<AdminOverheadQuery>,
) -> Result<Response, ApiError> {
    require_admin(&caller, AdminAccess::BillingRead)?;
    validate_window(query.from.as_deref(), query.to.as_deref())?;
    let csv = parse_csv(query.format.as_deref())?;
    let limit = page_limit(query.limit, MAX_LIMIT)?;
    let cursor = decode_cursor(query.cursor.as_deref())?;
    let filter = AdminOverheadFilter {
        from: query.from.clone(),
        to: query.to.clone(),
        tenant_id: query.tenant_id.map(TenantId),
        cursor: if csv { None } else { cursor },
        limit: if csv { CSV_LIMIT } else { limit },
    };
    let rows = state.store.list_admin_overhead(&filter).await?;
    let totals = state.store.admin_overhead_totals(&filter).await?;
    let indicators = cost_indicators(&totals, query.to.as_deref());
    let (rows, next_cursor) = if csv {
        if rows.len() as i64 > CSV_LIMIT {
            return Err(ApiError::BadRequest(
                "CSV export exceeds 100000 rows; narrow the range".into(),
            ));
        }
        (rows, None)
    } else {
        let has_more = rows.len() > usize::try_from(limit).unwrap_or(100);
        let mut rows = rows;
        if has_more {
            rows.truncate(usize::try_from(limit).unwrap_or(100));
        }
        let next = if has_more {
            rows.last()
                .map(|row| {
                    encode_cursor(&AdminReportCursor {
                        timestamp: None,
                        values: vec![
                            row.cause.clone(),
                            row.tenant_id
                                .map_or_else(String::new, |id| id.0.to_string()),
                        ],
                    })
                })
                .transpose()?
        } else {
            None
        };
        (rows, next)
    };
    if csv {
        let header = [
            "cause",
            "tenant_id",
            "raw_cost_usd",
            "markup_usd",
            "tenant_price_usd",
            "record_count",
            "unpriced_records",
            "provisional_records",
            "estimated_records",
            "estimated",
            "unpriced",
            "settling",
        ];
        let csv_rows = rows
            .iter()
            .map(|row| {
                vec![
                    row.cause.clone(),
                    optional_string(row.tenant_id.map(|id| id.0)),
                    row.raw_cost_usd.clone(),
                    row.markup_usd.clone(),
                    row.tenant_price_usd.clone(),
                    row.record_count.to_string(),
                    row.unpriced_records.to_string(),
                    row.provisional_records.to_string(),
                    row.estimated_records.to_string(),
                    (row.estimated_records > 0).to_string(),
                    (row.unpriced_records > 0).to_string(),
                    (row.provisional_records > 0).to_string(),
                ]
            })
            .collect();
        return Ok(csv_response("admin-overhead.csv", &header, csv_rows));
    }
    let report = AdminOverheadReport {
        from: query.from,
        to: query.to,
        rows: rows.into_iter().map(wire_overhead_row).collect(),
        next_cursor,
        totals: wire_totals(&totals),
        indicators,
    };
    Ok(Json(report).into_response())
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct AdminPerformanceQuery {
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    step: Option<String>,
}

#[utoipa::path(
    get,
    path = "/v1/admin/performance",
    operation_id = "getAdminPerformance",
    tag = "admin",
    summary = "Report throughput, latency percentiles, queue delay, errors and capacity",
    params(AdminPerformanceQuery),
    responses((status = 200, description = "Successful response", body = AdminPerformanceReport))
)]
pub(crate) async fn get_admin_performance(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<AdminPerformanceQuery>,
) -> Result<Json<AdminPerformanceReport>, ApiError> {
    require_admin(&caller, AdminAccess::BillingRead)?;
    validate_window(query.from.as_deref(), query.to.as_deref())?;
    let step = query
        .step
        .as_deref()
        .map(|value| {
            AdminReportStep::parse(value)
                .ok_or_else(|| ApiError::BadRequest("step must be hour, day or month".into()))
        })
        .transpose()?;
    let data = state
        .store
        .admin_performance_data(&AdminPerformanceFilter {
            from: query.from.clone(),
            to: query.to.clone(),
            step,
        })
        .await?;
    let report = build_performance_report(query.from, query.to, step, data);
    Ok(Json(report))
}

fn build_performance_report(
    from: Option<String>,
    to: Option<String>,
    step: Option<AdminReportStep>,
    data: AdminPerformanceData,
) -> AdminPerformanceReport {
    let mut throughput = Vec::new();
    let mut latency = Vec::new();
    let mut queue_delay = Vec::new();
    let mut errors = Vec::new();
    for series in &data.series {
        match series.metric.as_str() {
            "sap.api.requests"
            | "sap.jobs.completed"
            | "sap.jobs.retries"
            | "sap.model.audio.seconds"
            | "sap.model.audio.throughput" => throughput.push(throughput_row(series)),
            "sap.api.errors" | "sap.jobs.failures" | "sap.model.errors" => {
                errors.push(error_row(series));
            }
            "http.server.request.duration"
            | "gen_ai.client.operation.duration"
            | "gen_ai.server.request.duration"
            | "sap.worker.stage.duration"
            | "sap.model.load.duration"
            | "sap.live.time_to_first_words"
            | "sap.live.audio_lag"
            | "db.client.operation.duration" => latency.push(latency_row(series)),
            "sap.jobs.queue.age" | "sap.model.queue.duration" => {
                queue_delay.push(latency_row(series));
            }
            _ => {}
        }
    }
    let machines = data
        .machines
        .into_iter()
        .map(|machine| {
            let hardware = &machine.hardware;
            let cpu_count = hardware
                .get("cpu_count")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let memory_bytes = hardware
                .get("memory_total_bytes")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let gpus = hardware.get("gpus").and_then(Value::as_array);
            let gpu_count = gpus.map_or(0, |items| i64::try_from(items.len()).unwrap_or(0));
            let gpu_memory_mb = gpus.map_or(0.0, |items| {
                items
                    .iter()
                    .filter_map(|gpu| gpu.get("memory_total_mb").and_then(Value::as_f64))
                    .sum()
            });
            AdminPerformanceMachine {
                machine_id: machine.machine_id,
                service_name: machine.service_name,
                service_role: machine.service_role,
                instance_type: machine.instance_type,
                uptime_seconds: machine.uptime_seconds,
                gpu_device_share: machine.gpu_device_share,
                cpu_count,
                memory_bytes,
                gpu_count,
                gpu_memory_mb,
            }
        })
        .collect();
    let queues = data
        .queues
        .into_iter()
        .map(|queue| AdminPerformanceQueueDepth {
            queue: queue.queue,
            work_kind: queue.work_kind,
            pending: queue.pending,
            leased: queue.leased,
            oldest_pending_seconds: queue.oldest_pending_age_seconds,
        })
        .collect();
    AdminPerformanceReport {
        from: from.clone(),
        to: to.clone(),
        step: step.map(|step| step.as_str().to_owned()),
        throughput,
        latency,
        queue_delay,
        errors,
        capacity: AdminPerformanceCapacity {
            queues,
            machines,
            active_workers: data.active_workers,
            active_leases: data.active_leases,
        },
        indicators: AdminReportIndicators {
            estimated: false,
            unpriced: false,
            settling: window_is_open(to.as_deref()),
            unpriced_records: 0,
            provisional_records: 0,
            estimated_records: 0,
        },
    }
}

fn label(series: &AdminPerformanceSeries, key: &str) -> Option<String> {
    series.labels.get(key).cloned()
}

fn throughput_row(series: &AdminPerformanceSeries) -> AdminPerformanceThroughputRow {
    AdminPerformanceThroughputRow {
        bucket_start: series.bucket_start.clone(),
        metric: series.metric.clone(),
        service_name: series.service_name.clone(),
        service_role: series.service_role.clone(),
        operation: label(series, "gen_ai.operation.name"),
        model: label(series, "gen_ai.request.model"),
        queue: label(series, "queue"),
        work_kind: label(series, "work_kind"),
        route: label(series, "http.route"),
        count: series.count,
        total: series.total,
        average: if series.kind == "histogram" && series.count > 0 {
            Some(series.total / series.count as f64)
        } else {
            None
        },
    }
}

fn error_row(series: &AdminPerformanceSeries) -> AdminPerformanceErrorRow {
    AdminPerformanceErrorRow {
        bucket_start: series.bucket_start.clone(),
        metric: series.metric.clone(),
        service_name: series.service_name.clone(),
        service_role: series.service_role.clone(),
        operation: label(series, "gen_ai.operation.name"),
        model: label(series, "gen_ai.request.model"),
        queue: label(series, "queue"),
        work_kind: label(series, "work_kind"),
        route: label(series, "http.route"),
        method: label(series, "http.request.method"),
        status_code: label(series, "http.response.status_code"),
        error_type: label(series, "error.type"),
        count: series.total,
    }
}

fn histogram_percentile(series: &AdminPerformanceSeries, quantile: f64) -> f64 {
    if series.count <= 0 || series.bucket_counts.is_empty() {
        return 0.0;
    }
    let target = (quantile * series.count as f64).ceil().max(1.0);
    let mut cumulative = 0_i64;
    for (index, count) in series.bucket_counts.iter().enumerate() {
        if *count <= 0 {
            continue;
        }
        let lower = if index == 0 {
            0.0
        } else {
            series.bucket_bounds.get(index - 1).copied().unwrap_or(0.0)
        };
        let upper = series
            .bucket_bounds
            .get(index)
            .copied()
            .unwrap_or_else(|| series.max.unwrap_or(lower).max(lower));
        let next = cumulative + *count;
        if target <= next as f64 {
            let position = (target - cumulative as f64) / *count as f64;
            return lower + (upper - lower) * position.clamp(0.0, 1.0);
        }
        cumulative = next;
    }
    series.max.unwrap_or(0.0)
}

fn latency_row(series: &AdminPerformanceSeries) -> AdminPerformanceLatencyRow {
    let average = if series.count > 0 {
        series.total / series.count as f64
    } else {
        0.0
    };
    AdminPerformanceLatencyRow {
        bucket_start: series.bucket_start.clone(),
        metric: series.metric.clone(),
        service_name: series.service_name.clone(),
        service_role: series.service_role.clone(),
        operation: label(series, "gen_ai.operation.name"),
        model: label(series, "gen_ai.request.model"),
        queue: label(series, "queue"),
        work_kind: label(series, "work_kind"),
        route: label(series, "http.route"),
        stage: label(series, "stage"),
        status: label(series, "status"),
        count: series.count,
        average_seconds: average,
        p50_seconds: histogram_percentile(series, 0.50),
        p90_seconds: histogram_percentile(series, 0.90),
        p95_seconds: histogram_percentile(series, 0.95),
        p99_seconds: histogram_percentile(series, 0.99),
        max_seconds: series.max.unwrap_or(0.0).max(0.0),
    }
}
