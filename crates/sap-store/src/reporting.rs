//! Admin usage, cost and performance reporting over durable rollups.

use std::collections::BTreeMap;

use sap_domain::{AppId, RecordingId, TenantId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::{MachineHeartbeatRecord, QueueDepth, Store, StoreError};

/// Time bucket step for admin reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminReportStep {
    /// Hourly buckets.
    Hour,
    /// Daily buckets.
    Day,
    /// Monthly buckets aggregated from daily rollups.
    Month,
}

impl AdminReportStep {
    /// Maps a query parameter to a step.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "hour" | "hourly" => Some(Self::Hour),
            "day" | "daily" => Some(Self::Day),
            "month" | "monthly" => Some(Self::Month),
            _ => None,
        }
    }

    /// Stable wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hour => "hour",
            Self::Day => "day",
            Self::Month => "month",
        }
    }

    fn rollup_granularity(self) -> &'static str {
        match self {
            Self::Hour => "hour",
            Self::Day | Self::Month => "day",
        }
    }

    fn bucket_expr(self, column: &str) -> String {
        match self {
            Self::Hour | Self::Day => column.to_owned(),
            Self::Month => {
                format!("date_trunc('month', {column} AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'")
            }
        }
    }
}

/// Usage report grouping dimension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminUsageGroup {
    /// Owning tenant.
    Tenant,
    /// Owning app.
    App,
    /// Internal sap user id.
    User,
    /// Recording id.
    Recording,
    /// Model id.
    Model,
    /// Machine id.
    Machine,
    /// Usage resource kind.
    ResourceType,
    /// Metered operation.
    Operation,
    /// Usage dimension.
    Dimension,
}

impl AdminUsageGroup {
    /// Parses one group name.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "tenant" | "tenant_id" => Some(Self::Tenant),
            "app" | "app_id" => Some(Self::App),
            "user" | "user_id" | "app_user_id" => Some(Self::User),
            "recording" | "recording_id" => Some(Self::Recording),
            "model" => Some(Self::Model),
            "machine" => Some(Self::Machine),
            "resource_type" | "resource_kind" => Some(Self::ResourceType),
            "operation" => Some(Self::Operation),
            "dimension" => Some(Self::Dimension),
            _ => None,
        }
    }

    /// Stable column name used in responses and cursors.
    #[must_use]
    pub const fn field(self) -> &'static str {
        match self {
            Self::Tenant => "tenant_id",
            Self::App => "app_id",
            Self::User => "user_id",
            Self::Recording => "recording_id",
            Self::Model => "model",
            Self::Machine => "machine",
            Self::ResourceType => "resource_type",
            Self::Operation => "operation",
            Self::Dimension => "dimension",
        }
    }

    fn rollup_column(self) -> &'static str {
        match self {
            Self::Tenant => "tenant_id",
            Self::App => "app_id",
            Self::User => "app_user_id",
            Self::Recording => "recording_id",
            Self::Model => "model",
            Self::Machine => "machine",
            Self::ResourceType => "resource_kind",
            Self::Operation => "operation",
            Self::Dimension => "dimension",
        }
    }
}

/// Cost report grouping dimension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminCostGroup {
    /// Owning tenant.
    Tenant,
    /// Owning app.
    App,
    /// Internal sap user id.
    User,
    /// Recording id.
    Recording,
    /// Model id.
    Model,
    /// Machine id.
    Machine,
    /// Usage resource kind.
    ResourceType,
    /// Cost category.
    Category,
    /// Attributed, idle or overhead billing class.
    BillingClass,
    /// Deployment overhead cause.
    OverheadCause,
    /// Metered operation.
    Operation,
    /// Usage dimension.
    Dimension,
}

impl AdminCostGroup {
    /// Parses one group name.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "tenant" | "tenant_id" => Some(Self::Tenant),
            "app" | "app_id" => Some(Self::App),
            "user" | "user_id" | "app_user_id" => Some(Self::User),
            "recording" | "recording_id" => Some(Self::Recording),
            "model" => Some(Self::Model),
            "machine" => Some(Self::Machine),
            "resource_type" | "resource_kind" => Some(Self::ResourceType),
            "category" => Some(Self::Category),
            "billing_class" => Some(Self::BillingClass),
            "cause" | "overhead_cause" => Some(Self::OverheadCause),
            "operation" => Some(Self::Operation),
            "dimension" => Some(Self::Dimension),
            _ => None,
        }
    }

    /// Stable field name used in responses and cursors.
    #[must_use]
    pub const fn field(self) -> &'static str {
        match self {
            Self::Tenant => "tenant_id",
            Self::App => "app_id",
            Self::User => "user_id",
            Self::Recording => "recording_id",
            Self::Model => "model",
            Self::Machine => "machine",
            Self::ResourceType => "resource_type",
            Self::Category => "category",
            Self::BillingClass => "billing_class",
            Self::OverheadCause => "overhead_cause",
            Self::Operation => "operation",
            Self::Dimension => "dimension",
        }
    }

    fn rollup_column(self) -> &'static str {
        match self {
            Self::Tenant => "tenant_id",
            Self::App => "app_id",
            Self::User => "app_user_id",
            Self::Recording => "recording_id",
            Self::Model => "model",
            Self::Machine => "machine",
            Self::ResourceType => "resource_kind",
            Self::Category => "category",
            Self::BillingClass => "billing_class",
            Self::OverheadCause => "overhead_cause",
            Self::Operation => "operation",
            Self::Dimension => "dimension",
        }
    }
}

/// Opaque stable keyset cursor state (serialized by the API layer).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminReportCursor {
    /// Last time bucket start, when the result is time-bucketed.
    pub timestamp: Option<String>,
    /// Last group field values in ordering order; empty means none.
    pub values: Vec<String>,
}

/// Filters for `/v1/admin/usage`.
#[derive(Debug, Clone)]
pub struct AdminUsageFilter {
    /// Inclusive bucket start timestamp.
    pub from: Option<String>,
    /// Exclusive bucket start timestamp.
    pub to: Option<String>,
    /// Restrict to a tenant.
    pub tenant_id: Option<TenantId>,
    /// Restrict to an app.
    pub app_id: Option<AppId>,
    /// Restrict to an internal user id.
    pub app_user_id: Option<Uuid>,
    /// Restrict to a recording.
    pub recording_id: Option<RecordingId>,
    /// Restrict to a model id.
    pub model: Option<String>,
    /// Restrict to a machine id.
    pub machine: Option<String>,
    /// Restrict to a resource kind.
    pub resource_kind: Option<String>,
    /// Grouping dimensions in request order.
    pub groups: Vec<AdminUsageGroup>,
    /// Time bucket step.
    pub step: AdminReportStep,
    /// Stable cursor from the previous page.
    pub cursor: Option<AdminReportCursor>,
    /// Maximum rows to return.
    pub limit: i64,
}

/// One aggregated usage row.
#[derive(Debug, Clone)]
pub struct AdminUsageRow {
    /// Bucket start in RFC 3339 UTC.
    pub bucket_start: String,
    /// Tenant grouping value.
    pub tenant_id: Option<TenantId>,
    /// App grouping value.
    pub app_id: Option<AppId>,
    /// Internal user grouping value.
    pub app_user_id: Option<Uuid>,
    /// Recording grouping value.
    pub recording_id: Option<RecordingId>,
    /// Model grouping value.
    pub model: Option<String>,
    /// Machine grouping value.
    pub machine: Option<String>,
    /// Resource kind grouping value.
    pub resource_kind: Option<String>,
    /// Metered operation (always part of the usage key).
    pub operation: String,
    /// Usage dimension (always part of the usage key).
    pub dimension: String,
    /// Whether the row is tenant-billable.
    pub billable: bool,
    /// Overhead cause for non-billable rows.
    pub overhead_cause: Option<String>,
    /// Total amount.
    pub amount: f64,
    /// Portion recorded with estimated quality.
    pub estimated_amount: f64,
    /// Portion recorded with measured quality.
    pub measured_amount: f64,
    /// Number of ledger rollup records represented.
    pub record_count: i64,
    /// Whether any represented record was estimated.
    pub estimated: bool,
}

/// Global usage indicators for the filtered range.
#[derive(Debug, Clone, Copy, Default)]
pub struct AdminUsageIndicators {
    /// Whether any represented record was estimated.
    pub estimated: bool,
}

/// Filters for `/v1/admin/costs`.
#[derive(Debug, Clone)]
pub struct AdminCostFilter {
    /// Inclusive bucket start timestamp.
    pub from: Option<String>,
    /// Exclusive bucket start timestamp.
    pub to: Option<String>,
    /// Restrict to a tenant.
    pub tenant_id: Option<TenantId>,
    /// Restrict to an app.
    pub app_id: Option<AppId>,
    /// Restrict to an internal user id.
    pub app_user_id: Option<Uuid>,
    /// Restrict to a recording.
    pub recording_id: Option<RecordingId>,
    /// Restrict to a model id.
    pub model: Option<String>,
    /// Restrict to a machine id.
    pub machine: Option<String>,
    /// Restrict to a resource kind.
    pub resource_kind: Option<String>,
    /// Grouping dimensions in request order.
    pub groups: Vec<AdminCostGroup>,
    /// Time bucket step.
    pub step: AdminReportStep,
    /// Stable cursor from the previous page.
    pub cursor: Option<AdminReportCursor>,
    /// Maximum rows to return.
    pub limit: i64,
}

/// One aggregated cost row with exact decimal text amounts.
#[derive(Debug, Clone)]
pub struct AdminCostRow {
    /// Bucket start in RFC 3339 UTC.
    pub bucket_start: String,
    /// Tenant grouping value.
    pub tenant_id: Option<TenantId>,
    /// App grouping value.
    pub app_id: Option<AppId>,
    /// Internal user grouping value.
    pub app_user_id: Option<Uuid>,
    /// Recording grouping value.
    pub recording_id: Option<RecordingId>,
    /// Model grouping value.
    pub model: Option<String>,
    /// Machine grouping value.
    pub machine: Option<String>,
    /// Resource kind grouping value.
    pub resource_kind: Option<String>,
    /// Category grouping value.
    pub category: Option<String>,
    /// Billing class grouping value.
    pub billing_class: Option<String>,
    /// Overhead cause grouping value.
    pub overhead_cause: Option<String>,
    /// Operation grouping value.
    pub operation: Option<String>,
    /// Dimension grouping value.
    pub dimension: Option<String>,
    /// Raw cost.
    pub raw_cost_usd: String,
    /// Tenant markup.
    pub markup_usd: String,
    /// Tenant price (raw + markup; admin-only lines are zero).
    pub tenant_price_usd: String,
    /// Attributed raw cost.
    pub attributed_raw_cost_usd: String,
    /// Overhead raw cost.
    pub overhead_raw_cost_usd: String,
    /// Idle raw cost.
    pub idle_raw_cost_usd: String,
    /// Number of cost records represented.
    pub record_count: i64,
    /// Unpriced cost records represented.
    pub unpriced_records: i64,
    /// Provisional (still settling) cost records represented.
    pub provisional_records: i64,
    /// Estimated cost records represented.
    pub estimated_records: i64,
}

/// Exact cost totals for the filtered range.
#[derive(Debug, Clone)]
pub struct AdminCostTotals {
    /// Raw cost.
    pub raw_cost_usd: String,
    /// Tenant markup.
    pub markup_usd: String,
    /// Tenant price.
    pub tenant_price_usd: String,
    /// Attributed raw cost.
    pub attributed_raw_cost_usd: String,
    /// Overhead raw cost.
    pub overhead_raw_cost_usd: String,
    /// Idle raw cost.
    pub idle_raw_cost_usd: String,
    /// Cost record count.
    pub record_count: i64,
    /// Unpriced cost records.
    pub unpriced_records: i64,
    /// Provisional cost records.
    pub provisional_records: i64,
    /// Estimated cost records.
    pub estimated_records: i64,
}

/// Filters for `/v1/admin/costs/machines`.
#[derive(Debug, Clone)]
pub struct AdminMachineCostFilter {
    /// Inclusive bucket start timestamp.
    pub from: Option<String>,
    /// Exclusive bucket start timestamp.
    pub to: Option<String>,
    /// Restrict to one machine.
    pub machine: Option<String>,
    /// Stable machine cursor.
    pub cursor: Option<String>,
    /// Maximum rows to return.
    pub limit: i64,
}

/// One machine's cost, use and idle time.
#[derive(Debug, Clone)]
pub struct AdminMachineCostRow {
    /// Machine id.
    pub machine: String,
    /// Attributed machine seconds.
    pub attributed_seconds: f64,
    /// Idle machine seconds.
    pub idle_seconds: f64,
    /// Reconciled uptime seconds.
    pub uptime_seconds: f64,
    /// Fraction of uptime attributed to work.
    pub utilization: f64,
    /// Raw cost total.
    pub raw_cost_usd: String,
    /// Tenant markup total.
    pub markup_usd: String,
    /// Tenant price total.
    pub tenant_price_usd: String,
    /// Attributed raw cost.
    pub attributed_raw_cost_usd: String,
    /// Overhead raw cost.
    pub overhead_raw_cost_usd: String,
    /// Idle raw cost.
    pub idle_raw_cost_usd: String,
    /// Cost record count.
    pub record_count: i64,
    /// Unpriced cost records.
    pub unpriced_records: i64,
    /// Provisional cost records.
    pub provisional_records: i64,
    /// Estimated cost records.
    pub estimated_records: i64,
}

/// Filters for `/v1/admin/costs/overhead`.
#[derive(Debug, Clone)]
pub struct AdminOverheadFilter {
    /// Inclusive bucket start timestamp.
    pub from: Option<String>,
    /// Exclusive bucket start timestamp.
    pub to: Option<String>,
    /// Restrict to costs attributed to one tenant id.
    pub tenant_id: Option<TenantId>,
    /// Cursor over `(cause, tenant_id)`.
    pub cursor: Option<AdminReportCursor>,
    /// Maximum rows to return.
    pub limit: i64,
}

/// One overhead or idle cost row grouped by cause and tenant.
#[derive(Debug, Clone)]
pub struct AdminOverheadRow {
    /// `failed_attempt`, `shadow_model`, `reembedding`, `evaluation`, `email`,
    /// `shared_service`, or `idle`.
    pub cause: String,
    /// Tenant id when one is involved; deployment-wide rows are `None`.
    pub tenant_id: Option<TenantId>,
    /// Raw cost.
    pub raw_cost_usd: String,
    /// Markup (zero for admin-only lines).
    pub markup_usd: String,
    /// Tenant price (zero for admin-only lines).
    pub tenant_price_usd: String,
    /// Cost record count.
    pub record_count: i64,
    /// Unpriced cost records.
    pub unpriced_records: i64,
    /// Provisional cost records.
    pub provisional_records: i64,
    /// Estimated cost records.
    pub estimated_records: i64,
}

/// Filters for `/v1/admin/performance`.
#[derive(Debug, Clone)]
pub struct AdminPerformanceFilter {
    /// Inclusive start timestamp.
    pub from: Option<String>,
    /// Exclusive end timestamp.
    pub to: Option<String>,
    /// Optional time bucket step; `None` aggregates the whole range.
    pub step: Option<AdminReportStep>,
}

/// One combined performance series (all replicas and minutes combined).
#[derive(Debug, Clone)]
pub struct AdminPerformanceSeries {
    /// Bucket start in RFC 3339 UTC, when time-bucketed.
    pub bucket_start: Option<String>,
    /// Service name.
    pub service_name: String,
    /// Service role.
    pub service_role: String,
    /// Metric name.
    pub metric: String,
    /// Instrument kind.
    pub kind: String,
    /// Metric unit.
    pub unit: String,
    /// Safe metric labels.
    pub labels: BTreeMap<String, String>,
    /// Combined observation count.
    pub count: i64,
    /// Combined sum.
    pub total: f64,
    /// Minimum observed value.
    pub min: Option<f64>,
    /// Maximum observed value.
    pub max: Option<f64>,
    /// Combined histogram bucket bounds.
    pub bucket_bounds: Vec<f64>,
    /// Combined histogram bucket counts (non-cumulative).
    pub bucket_counts: Vec<i64>,
}

/// Combined performance data for the requested range.
#[derive(Debug, Clone)]
pub struct AdminPerformanceData {
    /// Combined time series.
    pub series: Vec<AdminPerformanceSeries>,
    /// Current queue depths.
    pub queues: Vec<QueueDepth>,
    /// Latest machine heartbeats.
    pub machines: Vec<MachineHeartbeatRecord>,
    /// Distinct workers holding active leases.
    pub active_workers: i64,
    /// Active work leases.
    pub active_leases: i64,
}

const PERFORMANCE_METRICS: &[&str] = &[
    "http.server.request.duration",
    "http.server.active_requests",
    "sap.api.requests",
    "sap.api.errors",
    "sap.live.time_to_first_words",
    "sap.live.audio_lag",
    "sap.live.reconnects",
    "sap.jobs.queue.depth",
    "sap.jobs.queue.oldest_age",
    "sap.jobs.queue.age",
    "sap.jobs.completed",
    "sap.jobs.failures",
    "sap.jobs.retries",
    "sap.worker.stage.duration",
    "gen_ai.client.operation.duration",
    "gen_ai.server.request.duration",
    "sap.model.audio.seconds",
    "sap.model.audio.throughput",
    "sap.model.batch.size",
    "sap.model.load.duration",
    "sap.model.errors",
    "sap.model.queue.duration",
    "db.client.operation.duration",
];

fn ensure_groups(cursor: Option<&AdminReportCursor>, expected: usize) -> Result<(), StoreError> {
    if let Some(cursor) = cursor
        && cursor.values.len() != expected
    {
        return Err(StoreError::Validation(
            "report cursor does not match group_by".into(),
        ));
    }
    Ok(())
}

fn cursor_clause(
    alias: &str,
    timestamp_column: Option<&str>,
    fields: &[&str],
    start_param: usize,
) -> (String, usize) {
    if fields.is_empty() && timestamp_column.is_none() {
        return (String::new(), start_param);
    }
    let mut params = Vec::new();
    if let Some(column) = timestamp_column {
        params.push(format!("${}::text::timestamptz", start_param));
        let _ = column;
    }
    for _ in 0..fields.len() {
        params.push(format!("${}::text", start_param + params.len()));
    }
    let mut lhs = Vec::new();
    if let Some(column) = timestamp_column {
        lhs.push(format!("{alias}.{column}"));
    }
    for field in fields {
        lhs.push(format!("COALESCE({alias}.{field}::text, '')"));
    }
    let rhs = params.join(", ");
    let condition = format!(
        "AND (${}::text IS NULL OR ({}) > ({rhs}))",
        start_param,
        lhs.join(", ")
    );
    (condition, start_param + params.len())
}

fn usage_group_fields(groups: &[AdminUsageGroup]) -> Vec<&'static str> {
    let mut fields = Vec::new();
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
}

fn cost_group_fields(groups: &[AdminCostGroup]) -> Vec<&'static str> {
    let mut fields = Vec::new();
    for group in groups {
        let field = group.field();
        if !fields.contains(&field) {
            fields.push(field);
        }
    }
    fields
}

impl Store {
    /// Aggregates durable usage rollups for the admin usage report.
    pub async fn list_admin_usage(
        &self,
        filter: &AdminUsageFilter,
    ) -> Result<Vec<AdminUsageRow>, StoreError> {
        let fields = usage_group_fields(&filter.groups);
        ensure_groups(filter.cursor.as_ref(), fields.len())?;
        let mut group_names: Vec<&str> = filter.groups.iter().map(|group| group.field()).collect();
        group_names.sort_unstable();
        group_names.dedup();
        let bucket_expr = filter.step.bucket_expr("s.bucket_start");
        let mut select = vec![format!("{bucket_expr} AS bucket_start")];
        for (column, field, null) in [
            ("tenant_id", "tenant_id", "NULL::uuid"),
            ("app_id", "app_id", "NULL::uuid"),
            ("app_user_id", "user_id", "NULL::uuid"),
            ("recording_id", "recording_id", "NULL::uuid"),
            ("model", "model", "NULL::text"),
            ("machine", "machine", "NULL::text"),
            ("resource_kind", "resource_type", "NULL::text"),
        ] {
            if group_names.contains(&field) {
                if column == field {
                    select.push(format!("s.{column}"));
                } else {
                    select.push(format!("s.{column} AS {field}"));
                }
            } else {
                select.push(format!("{null} AS {field}"));
            }
        }
        select.push("s.operation".into());
        select.push("s.dimension".into());
        select.push("s.billable".into());
        select.push("s.overhead_cause".into());
        select.push("SUM(s.amount) AS amount".into());
        select.push(
            "SUM(s.amount) FILTER (WHERE s.quality = 'estimated') AS estimated_amount".into(),
        );
        select
            .push("SUM(s.amount) FILTER (WHERE s.quality = 'measured') AS measured_amount".into());
        select.push("SUM(s.record_count)::bigint AS record_count".into());
        let mut group_by = vec![bucket_expr.clone()];
        for group in &filter.groups {
            let column = format!("s.{}", group.rollup_column());
            if !group_by.contains(&column) {
                group_by.push(column);
            }
        }
        for inherent in [
            "s.operation",
            "s.dimension",
            "s.billable",
            "s.overhead_cause",
        ] {
            if !group_by.iter().any(|entry| entry == inherent) {
                group_by.push(inherent.to_owned());
            }
        }
        let (condition, next_param) = cursor_clause("q", Some("bucket_start"), &fields, 11);
        let limit_param = next_param;
        let order_fields = if fields.is_empty() {
            String::new()
        } else {
            format!(
                ", {}",
                fields
                    .iter()
                    .map(|field| format!("COALESCE(q.{field}::text, '')"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let sql = format!(
            "SELECT to_char(q.bucket_start AT TIME ZONE 'UTC', \
                    'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS bucket_start, \
                q.tenant_id, q.app_id, q.user_id AS app_user_id, q.recording_id, q.model, \
                q.machine, q.resource_type AS resource_kind, q.operation, q.dimension, \
                q.billable, q.overhead_cause, \
                q.amount, COALESCE(q.estimated_amount, 0) AS estimated_amount, \
                COALESCE(q.measured_amount, 0) AS measured_amount, q.record_count \
             FROM (SELECT {} FROM usage_rollups s \
                   WHERE s.granularity = $1 \
                     AND ($2::text IS NULL OR s.bucket_start >= $2::text::timestamptz) \
                     AND ($3::text IS NULL OR s.bucket_start < $3::text::timestamptz) \
                     AND ($4::uuid IS NULL OR s.tenant_id = $4) \
                     AND ($5::uuid IS NULL OR s.app_id = $5) \
                     AND ($6::uuid IS NULL OR s.app_user_id = $6) \
                     AND ($7::uuid IS NULL OR s.recording_id = $7) \
                     AND ($8::text IS NULL OR s.model = $8) \
                     AND ($9::text IS NULL OR s.machine = $9) \
                     AND ($10::text IS NULL OR s.resource_kind = $10) \
                   GROUP BY {}) q \
             WHERE true {condition} \
             ORDER BY q.bucket_start{order_fields} LIMIT ${limit_param}",
            select.join(", "),
            group_by.join(", ")
        );
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(filter.step.rollup_granularity())
            .bind(filter.from.as_deref())
            .bind(filter.to.as_deref())
            .bind(filter.tenant_id.map(|id| id.0))
            .bind(filter.app_id.map(|id| id.0))
            .bind(filter.app_user_id)
            .bind(filter.recording_id.map(|id| id.0))
            .bind(filter.model.as_deref())
            .bind(filter.machine.as_deref())
            .bind(filter.resource_kind.as_deref());
        if let Some(cursor) = &filter.cursor {
            query = query.bind(cursor.timestamp.as_deref());
            for value in &cursor.values {
                query = query.bind(value.as_str());
            }
        } else {
            query = query.bind(Option::<&str>::None);
            for _ in &fields {
                query = query.bind(Option::<&str>::None);
            }
        }
        query = query.bind(filter.limit.clamp(1, 100_000) + 1);
        let rows = query.fetch_all(&self.pool).await?;
        rows.iter()
            .map(|row| {
                let estimated_amount: f64 = row.try_get("estimated_amount")?;
                Ok(AdminUsageRow {
                    bucket_start: row.try_get("bucket_start")?,
                    tenant_id: row.try_get::<Option<Uuid>, _>("tenant_id")?.map(TenantId),
                    app_id: row.try_get::<Option<Uuid>, _>("app_id")?.map(AppId),
                    app_user_id: row.try_get("app_user_id")?,
                    recording_id: row
                        .try_get::<Option<Uuid>, _>("recording_id")?
                        .map(RecordingId),
                    model: row.try_get("model")?,
                    machine: row.try_get("machine")?,
                    resource_kind: row.try_get("resource_kind")?,
                    operation: row.try_get("operation")?,
                    dimension: row.try_get("dimension")?,
                    billable: row.try_get("billable")?,
                    overhead_cause: row.try_get("overhead_cause")?,
                    amount: row.try_get("amount")?,
                    estimated_amount,
                    measured_amount: row.try_get("measured_amount")?,
                    record_count: row.try_get("record_count")?,
                    estimated: estimated_amount != 0.0,
                })
            })
            .collect()
    }

    /// Returns global usage indicators for the filtered range.
    pub async fn admin_usage_indicators(
        &self,
        filter: &AdminUsageFilter,
    ) -> Result<AdminUsageIndicators, StoreError> {
        let row = sqlx::query(
            "SELECT COALESCE(BOOL_OR(s.quality = 'estimated'), false) AS estimated \
             FROM usage_rollups s \
             WHERE s.granularity = $1 \
               AND ($2::text IS NULL OR s.bucket_start >= $2::text::timestamptz) \
               AND ($3::text IS NULL OR s.bucket_start < $3::text::timestamptz) \
               AND ($4::uuid IS NULL OR s.tenant_id = $4) \
               AND ($5::uuid IS NULL OR s.app_id = $5) \
               AND ($6::uuid IS NULL OR s.app_user_id = $6) \
               AND ($7::uuid IS NULL OR s.recording_id = $7) \
               AND ($8::text IS NULL OR s.model = $8) \
               AND ($9::text IS NULL OR s.machine = $9) \
               AND ($10::text IS NULL OR s.resource_kind = $10)",
        )
        .bind(filter.step.rollup_granularity())
        .bind(filter.from.as_deref())
        .bind(filter.to.as_deref())
        .bind(filter.tenant_id.map(|id| id.0))
        .bind(filter.app_id.map(|id| id.0))
        .bind(filter.app_user_id)
        .bind(filter.recording_id.map(|id| id.0))
        .bind(filter.model.as_deref())
        .bind(filter.machine.as_deref())
        .bind(filter.resource_kind.as_deref())
        .fetch_one(&self.pool)
        .await?;
        Ok(AdminUsageIndicators {
            estimated: row.try_get("estimated")?,
        })
    }

    /// Aggregates durable cost rollups for the admin cost report.
    pub async fn list_admin_costs(
        &self,
        filter: &AdminCostFilter,
    ) -> Result<Vec<AdminCostRow>, StoreError> {
        let fields = cost_group_fields(&filter.groups);
        ensure_groups(filter.cursor.as_ref(), fields.len())?;
        let mut group_names: Vec<&str> = filter.groups.iter().map(|group| group.field()).collect();
        group_names.sort_unstable();
        group_names.dedup();
        let bucket_expr = filter.step.bucket_expr("s.bucket_start");
        let mut select = vec![format!("{bucket_expr} AS bucket_start")];
        for (column, field, null) in [
            ("tenant_id", "tenant_id", "NULL::uuid"),
            ("app_id", "app_id", "NULL::uuid"),
            ("app_user_id", "user_id", "NULL::uuid"),
            ("recording_id", "recording_id", "NULL::uuid"),
            ("model", "model", "NULL::text"),
            ("machine", "machine", "NULL::text"),
            ("resource_kind", "resource_type", "NULL::text"),
            ("category", "category", "NULL::text"),
            ("billing_class", "billing_class", "NULL::text"),
            ("overhead_cause", "overhead_cause", "NULL::text"),
            ("operation", "operation", "NULL::text"),
            ("dimension", "dimension", "NULL::text"),
        ] {
            if group_names.contains(&field) {
                if column == field {
                    select.push(format!("s.{column}"));
                } else {
                    select.push(format!("s.{column} AS {field}"));
                }
            } else {
                select.push(format!("{null} AS {field}"));
            }
        }
        select.push("COALESCE(SUM(s.raw_cost_usd), 0)::text AS raw_cost_usd".into());
        select.push("COALESCE(SUM(s.markup_usd), 0)::text AS markup_usd".into());
        select.push("COALESCE(SUM(s.tenant_price_usd), 0)::text AS tenant_price_usd".into());
        select.push(
            "COALESCE(SUM(s.raw_cost_usd) FILTER (WHERE s.billing_class = 'attributed'), 0)::text AS attributed_raw_cost_usd".into(),
        );
        select.push(
            "COALESCE(SUM(s.raw_cost_usd) FILTER (WHERE s.billing_class = 'overhead'), 0)::text AS overhead_raw_cost_usd".into(),
        );
        select.push(
            "COALESCE(SUM(s.raw_cost_usd) FILTER (WHERE s.billing_class = 'idle'), 0)::text AS idle_raw_cost_usd".into(),
        );
        select.push("COALESCE(SUM(s.record_count), 0)::bigint AS record_count".into());
        select.push("COALESCE(SUM(s.unpriced_count), 0)::bigint AS unpriced_records".into());
        select.push("COALESCE(SUM(s.provisional_count), 0)::bigint AS provisional_records".into());
        select.push("COALESCE(SUM(s.estimated_count), 0)::bigint AS estimated_records".into());
        let mut group_by = vec![bucket_expr];
        for group in &filter.groups {
            let column = format!("s.{}", group.rollup_column());
            if !group_by.contains(&column) {
                group_by.push(column);
            }
        }
        let (condition, next_param) = cursor_clause("q", Some("bucket_start"), &fields, 11);
        let limit_param = next_param;
        let order_fields = if fields.is_empty() {
            String::new()
        } else {
            format!(
                ", {}",
                fields
                    .iter()
                    .map(|field| format!("COALESCE(q.{field}::text, '')"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let sql = format!(
            "SELECT to_char(q.bucket_start AT TIME ZONE 'UTC', \
                    'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS bucket_start, \
                q.tenant_id, q.app_id, q.user_id AS app_user_id, q.recording_id, q.model, \
                q.machine, q.resource_type AS resource_kind, q.category, q.billing_class, \
                q.overhead_cause, q.operation, q.dimension, q.raw_cost_usd, q.markup_usd, \
                q.tenant_price_usd, \
                q.attributed_raw_cost_usd, q.overhead_raw_cost_usd, q.idle_raw_cost_usd, \
                q.record_count, q.unpriced_records, q.provisional_records, q.estimated_records \
             FROM (SELECT {} FROM cost_rollups s \
                   WHERE s.granularity = $1 \
                     AND ($2::text IS NULL OR s.bucket_start >= $2::text::timestamptz) \
                     AND ($3::text IS NULL OR s.bucket_start < $3::text::timestamptz) \
                     AND ($4::uuid IS NULL OR s.tenant_id = $4) \
                     AND ($5::uuid IS NULL OR s.app_id = $5) \
                     AND ($6::uuid IS NULL OR s.app_user_id = $6) \
                     AND ($7::uuid IS NULL OR s.recording_id = $7) \
                     AND ($8::text IS NULL OR s.model = $8) \
                     AND ($9::text IS NULL OR s.machine = $9) \
                     AND ($10::text IS NULL OR s.resource_kind = $10) \
                   GROUP BY {}) q \
             WHERE true {condition} \
             ORDER BY q.bucket_start{order_fields} LIMIT ${limit_param}",
            select.join(", "),
            group_by.join(", ")
        );
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(filter.step.rollup_granularity())
            .bind(filter.from.as_deref())
            .bind(filter.to.as_deref())
            .bind(filter.tenant_id.map(|id| id.0))
            .bind(filter.app_id.map(|id| id.0))
            .bind(filter.app_user_id)
            .bind(filter.recording_id.map(|id| id.0))
            .bind(filter.model.as_deref())
            .bind(filter.machine.as_deref())
            .bind(filter.resource_kind.as_deref());
        if let Some(cursor) = &filter.cursor {
            query = query.bind(cursor.timestamp.as_deref());
            for value in &cursor.values {
                query = query.bind(value.as_str());
            }
        } else {
            query = query.bind(Option::<&str>::None);
            for _ in &fields {
                query = query.bind(Option::<&str>::None);
            }
        }
        query = query.bind(filter.limit.clamp(1, 100_000) + 1);
        let rows = query.fetch_all(&self.pool).await?;
        rows.iter()
            .map(|row| {
                let unpriced_records: i64 = row.try_get("unpriced_records")?;
                let provisional_records: i64 = row.try_get("provisional_records")?;
                let estimated_records: i64 = row.try_get("estimated_records")?;
                Ok(AdminCostRow {
                    bucket_start: row.try_get("bucket_start")?,
                    tenant_id: row.try_get::<Option<Uuid>, _>("tenant_id")?.map(TenantId),
                    app_id: row.try_get::<Option<Uuid>, _>("app_id")?.map(AppId),
                    app_user_id: row.try_get("app_user_id")?,
                    recording_id: row
                        .try_get::<Option<Uuid>, _>("recording_id")?
                        .map(RecordingId),
                    model: row.try_get("model")?,
                    machine: row.try_get("machine")?,
                    resource_kind: row.try_get("resource_kind")?,
                    category: row.try_get("category")?,
                    billing_class: row.try_get("billing_class")?,
                    overhead_cause: row.try_get("overhead_cause")?,
                    operation: row.try_get("operation")?,
                    dimension: row.try_get("dimension")?,
                    raw_cost_usd: row.try_get("raw_cost_usd")?,
                    markup_usd: row.try_get("markup_usd")?,
                    tenant_price_usd: row.try_get("tenant_price_usd")?,
                    attributed_raw_cost_usd: row.try_get("attributed_raw_cost_usd")?,
                    overhead_raw_cost_usd: row.try_get("overhead_raw_cost_usd")?,
                    idle_raw_cost_usd: row.try_get("idle_raw_cost_usd")?,
                    record_count: row.try_get("record_count")?,
                    unpriced_records,
                    provisional_records,
                    estimated_records,
                })
            })
            .collect()
    }

    /// Returns exact cost totals for the filtered range, including idle/overhead.
    pub async fn admin_cost_totals(
        &self,
        filter: &AdminCostFilter,
    ) -> Result<AdminCostTotals, StoreError> {
        let row = sqlx::query(
            "SELECT COALESCE(SUM(s.raw_cost_usd), 0)::text AS raw_cost_usd, \
                    COALESCE(SUM(s.markup_usd), 0)::text AS markup_usd, \
                    COALESCE(SUM(s.tenant_price_usd), 0)::text AS tenant_price_usd, \
                    COALESCE(SUM(s.raw_cost_usd) FILTER (WHERE s.billing_class = 'attributed'), 0)::text AS attributed_raw_cost_usd, \
                    COALESCE(SUM(s.raw_cost_usd) FILTER (WHERE s.billing_class = 'overhead'), 0)::text AS overhead_raw_cost_usd, \
                    COALESCE(SUM(s.raw_cost_usd) FILTER (WHERE s.billing_class = 'idle'), 0)::text AS idle_raw_cost_usd, \
                    COALESCE(SUM(s.record_count), 0)::bigint AS record_count, \
                    COALESCE(SUM(s.unpriced_count), 0)::bigint AS unpriced_records, \
                    COALESCE(SUM(s.provisional_count), 0)::bigint AS provisional_records, \
                    COALESCE(SUM(s.estimated_count), 0)::bigint AS estimated_records \
             FROM cost_rollups s \
             WHERE s.granularity = $1 \
               AND ($2::text IS NULL OR s.bucket_start >= $2::text::timestamptz) \
               AND ($3::text IS NULL OR s.bucket_start < $3::text::timestamptz) \
               AND ($4::uuid IS NULL OR s.tenant_id = $4) \
               AND ($5::uuid IS NULL OR s.app_id = $5) \
               AND ($6::uuid IS NULL OR s.app_user_id = $6) \
               AND ($7::uuid IS NULL OR s.recording_id = $7) \
               AND ($8::text IS NULL OR s.model = $8) \
               AND ($9::text IS NULL OR s.machine = $9) \
               AND ($10::text IS NULL OR s.resource_kind = $10)",
        )
        .bind(filter.step.rollup_granularity())
        .bind(filter.from.as_deref())
        .bind(filter.to.as_deref())
        .bind(filter.tenant_id.map(|id| id.0))
        .bind(filter.app_id.map(|id| id.0))
        .bind(filter.app_user_id)
        .bind(filter.recording_id.map(|id| id.0))
        .bind(filter.model.as_deref())
        .bind(filter.machine.as_deref())
        .bind(filter.resource_kind.as_deref())
        .fetch_one(&self.pool)
        .await?;
        cost_totals_from_row(&row)
    }

    /// Lists machine cost, use and idle time from hourly rollups and reconciliations.
    pub async fn list_admin_machine_costs(
        &self,
        filter: &AdminMachineCostFilter,
    ) -> Result<Vec<AdminMachineCostRow>, StoreError> {
        let rows = sqlx::query(
            "WITH costs AS ( \
                 SELECT c.machine, \
                        COALESCE(SUM(c.raw_cost_usd), 0)::text AS raw_cost_usd, \
                        COALESCE(SUM(c.markup_usd), 0)::text AS markup_usd, \
                        COALESCE(SUM(c.tenant_price_usd), 0)::text AS tenant_price_usd, \
                        COALESCE(SUM(c.raw_cost_usd) FILTER (WHERE c.billing_class = 'attributed'), 0)::text AS attributed_raw_cost_usd, \
                        COALESCE(SUM(c.raw_cost_usd) FILTER (WHERE c.billing_class = 'overhead'), 0)::text AS overhead_raw_cost_usd, \
                        COALESCE(SUM(c.raw_cost_usd) FILTER (WHERE c.billing_class = 'idle'), 0)::text AS idle_raw_cost_usd, \
                        COALESCE(SUM(c.record_count), 0)::bigint AS record_count, \
                        COALESCE(SUM(c.unpriced_count), 0)::bigint AS unpriced_records, \
                        COALESCE(SUM(c.provisional_count), 0)::bigint AS provisional_records, \
                        COALESCE(SUM(c.estimated_count), 0)::bigint AS estimated_records \
                 FROM cost_rollups c \
                 WHERE c.granularity = 'hour' AND c.machine IS NOT NULL \
                   AND ($1::text IS NULL OR c.bucket_start >= $1::text::timestamptz) \
                   AND ($2::text IS NULL OR c.bucket_start < $2::text::timestamptz) \
                   AND ($3::text IS NULL OR c.machine = $3) \
                 GROUP BY c.machine \
             ), time AS ( \
                 SELECT m.machine_id, \
                        COALESCE(SUM(m.attributed_seconds), 0)::double precision AS attributed_seconds, \
                        COALESCE(SUM(m.idle_seconds), 0)::double precision AS idle_seconds, \
                        COALESCE(SUM(m.uptime_seconds), 0)::double precision AS uptime_seconds \
                 FROM machine_hour_reconciliations m \
                 WHERE ($1::text IS NULL OR m.hour_start >= $1::text::timestamptz) \
                   AND ($2::text IS NULL OR m.hour_start < $2::text::timestamptz) \
                   AND ($3::text IS NULL OR m.machine_id = $3) \
                 GROUP BY m.machine_id \
             ), machines AS ( \
                 SELECT COALESCE(c.machine, t.machine_id) AS machine, \
                        COALESCE(t.attributed_seconds, 0) AS attributed_seconds, \
                        COALESCE(t.idle_seconds, 0) AS idle_seconds, \
                        COALESCE(t.uptime_seconds, 0) AS uptime_seconds, \
                        COALESCE(c.raw_cost_usd, '0') AS raw_cost_usd, \
                        COALESCE(c.markup_usd, '0') AS markup_usd, \
                        COALESCE(c.tenant_price_usd, '0') AS tenant_price_usd, \
                        COALESCE(c.attributed_raw_cost_usd, '0') AS attributed_raw_cost_usd, \
                        COALESCE(c.overhead_raw_cost_usd, '0') AS overhead_raw_cost_usd, \
                        COALESCE(c.idle_raw_cost_usd, '0') AS idle_raw_cost_usd, \
                        COALESCE(c.record_count, 0) AS record_count, \
                        COALESCE(c.unpriced_records, 0) AS unpriced_records, \
                        COALESCE(c.provisional_records, 0) AS provisional_records, \
                        COALESCE(c.estimated_records, 0) AS estimated_records \
                 FROM costs c FULL OUTER JOIN time t ON c.machine = t.machine_id \
             ) \
             SELECT * FROM machines \
             WHERE ($4::text IS NULL OR machine > $4) \
             ORDER BY machine LIMIT $5",
        )
        .bind(filter.from.as_deref())
        .bind(filter.to.as_deref())
        .bind(filter.machine.as_deref())
        .bind(filter.cursor.as_deref())
        .bind(filter.limit.clamp(1, 100_000) + 1)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                let attributed_seconds: f64 = row.try_get("attributed_seconds")?;
                let idle_seconds: f64 = row.try_get("idle_seconds")?;
                let uptime_seconds: f64 = row.try_get("uptime_seconds")?;
                Ok(AdminMachineCostRow {
                    machine: row.try_get("machine")?,
                    attributed_seconds,
                    idle_seconds,
                    uptime_seconds,
                    utilization: if uptime_seconds > 0.0 {
                        attributed_seconds / uptime_seconds
                    } else {
                        0.0
                    },
                    raw_cost_usd: row.try_get("raw_cost_usd")?,
                    markup_usd: row.try_get("markup_usd")?,
                    tenant_price_usd: row.try_get("tenant_price_usd")?,
                    attributed_raw_cost_usd: row.try_get("attributed_raw_cost_usd")?,
                    overhead_raw_cost_usd: row.try_get("overhead_raw_cost_usd")?,
                    idle_raw_cost_usd: row.try_get("idle_raw_cost_usd")?,
                    record_count: row.try_get("record_count")?,
                    unpriced_records: row.try_get("unpriced_records")?,
                    provisional_records: row.try_get("provisional_records")?,
                    estimated_records: row.try_get("estimated_records")?,
                })
            })
            .collect()
    }

    /// Returns cost totals for machine cost rows in the filtered range.
    pub async fn admin_machine_cost_totals(
        &self,
        filter: &AdminMachineCostFilter,
    ) -> Result<AdminCostTotals, StoreError> {
        let row = sqlx::query(
            "SELECT COALESCE(SUM(c.raw_cost_usd), 0)::text AS raw_cost_usd, \
                    COALESCE(SUM(c.markup_usd), 0)::text AS markup_usd, \
                    COALESCE(SUM(c.tenant_price_usd), 0)::text AS tenant_price_usd, \
                    COALESCE(SUM(c.raw_cost_usd) FILTER (WHERE c.billing_class = 'attributed'), 0)::text AS attributed_raw_cost_usd, \
                    COALESCE(SUM(c.raw_cost_usd) FILTER (WHERE c.billing_class = 'overhead'), 0)::text AS overhead_raw_cost_usd, \
                    COALESCE(SUM(c.raw_cost_usd) FILTER (WHERE c.billing_class = 'idle'), 0)::text AS idle_raw_cost_usd, \
                    COALESCE(SUM(c.record_count), 0)::bigint AS record_count, \
                    COALESCE(SUM(c.unpriced_count), 0)::bigint AS unpriced_records, \
                    COALESCE(SUM(c.provisional_count), 0)::bigint AS provisional_records, \
                    COALESCE(SUM(c.estimated_count), 0)::bigint AS estimated_records \
             FROM cost_rollups c \
             WHERE c.granularity = 'hour' AND c.machine IS NOT NULL \
               AND ($1::text IS NULL OR c.bucket_start >= $1::text::timestamptz) \
               AND ($2::text IS NULL OR c.bucket_start < $2::text::timestamptz) \
               AND ($3::text IS NULL OR c.machine = $3)",
        )
        .bind(filter.from.as_deref())
        .bind(filter.to.as_deref())
        .bind(filter.machine.as_deref())
        .fetch_one(&self.pool)
        .await?;
        cost_totals_from_row(&row)
    }

    /// Lists overhead and idle costs grouped by cause and tenant id.
    pub async fn list_admin_overhead(
        &self,
        filter: &AdminOverheadFilter,
    ) -> Result<Vec<AdminOverheadRow>, StoreError> {
        ensure_groups(filter.cursor.as_ref(), 2)?;
        let rows = sqlx::query(
            "WITH grouped AS ( \
                 SELECT CASE WHEN c.billing_class = 'idle' THEN 'idle' ELSE c.overhead_cause END AS cause, \
                        CASE WHEN c.tenant_id = '00000000-0000-0000-0000-000000000000'::uuid \
                             THEN NULL ELSE c.tenant_id END AS tenant_id, \
                        COALESCE(SUM(c.raw_cost_usd), 0)::text AS raw_cost_usd, \
                        COALESCE(SUM(c.markup_usd), 0)::text AS markup_usd, \
                        COALESCE(SUM(c.tenant_price_usd), 0)::text AS tenant_price_usd, \
                        COALESCE(SUM(c.record_count), 0)::bigint AS record_count, \
                        COALESCE(SUM(c.unpriced_count), 0)::bigint AS unpriced_records, \
                        COALESCE(SUM(c.provisional_count), 0)::bigint AS provisional_records, \
                        COALESCE(SUM(c.estimated_count), 0)::bigint AS estimated_records \
                 FROM cost_rollups c \
                 WHERE c.granularity = 'hour' AND c.billing_class IN ('overhead', 'idle') \
                   AND ($1::text IS NULL OR c.bucket_start >= $1::text::timestamptz) \
                   AND ($2::text IS NULL OR c.bucket_start < $2::text::timestamptz) \
                   AND ($3::uuid IS NULL OR (CASE WHEN c.tenant_id = '00000000-0000-0000-0000-000000000000'::uuid \
                                                  THEN NULL ELSE c.tenant_id END) = $3) \
                 GROUP BY 1, 2 \
             ) \
             SELECT * FROM grouped \
             WHERE ($4::text IS NULL OR (cause, COALESCE(tenant_id::text, '')) > ($4::text, $5::text)) \
             ORDER BY cause, COALESCE(tenant_id::text, '') LIMIT $6",
        )
        .bind(filter.from.as_deref())
        .bind(filter.to.as_deref())
        .bind(filter.tenant_id.map(|id| id.0))
        .bind(
            filter
                .cursor
                .as_ref()
                .and_then(|cursor| cursor.values.first())
                .map(String::as_str),
        )
        .bind(
            filter
                .cursor
                .as_ref()
                .and_then(|cursor| cursor.values.get(1))
                .map_or("", String::as_str),
        )
        .bind(filter.limit.clamp(1, 100_000) + 1)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(AdminOverheadRow {
                    cause: row.try_get("cause")?,
                    tenant_id: row.try_get::<Option<Uuid>, _>("tenant_id")?.map(TenantId),
                    raw_cost_usd: row.try_get("raw_cost_usd")?,
                    markup_usd: row.try_get("markup_usd")?,
                    tenant_price_usd: row.try_get("tenant_price_usd")?,
                    record_count: row.try_get("record_count")?,
                    unpriced_records: row.try_get("unpriced_records")?,
                    provisional_records: row.try_get("provisional_records")?,
                    estimated_records: row.try_get("estimated_records")?,
                })
            })
            .collect()
    }

    /// Returns overhead and idle cost totals for the filtered range.
    pub async fn admin_overhead_totals(
        &self,
        filter: &AdminOverheadFilter,
    ) -> Result<AdminCostTotals, StoreError> {
        let row = sqlx::query(
            "SELECT COALESCE(SUM(c.raw_cost_usd), 0)::text AS raw_cost_usd, \
                    COALESCE(SUM(c.markup_usd), 0)::text AS markup_usd, \
                    COALESCE(SUM(c.tenant_price_usd), 0)::text AS tenant_price_usd, \
                    '0'::text AS attributed_raw_cost_usd, \
                    COALESCE(SUM(c.raw_cost_usd) FILTER (WHERE c.billing_class = 'overhead'), 0)::text AS overhead_raw_cost_usd, \
                    COALESCE(SUM(c.raw_cost_usd) FILTER (WHERE c.billing_class = 'idle'), 0)::text AS idle_raw_cost_usd, \
                    COALESCE(SUM(c.record_count), 0)::bigint AS record_count, \
                    COALESCE(SUM(c.unpriced_count), 0)::bigint AS unpriced_records, \
                    COALESCE(SUM(c.provisional_count), 0)::bigint AS provisional_records, \
                    COALESCE(SUM(c.estimated_count), 0)::bigint AS estimated_records \
             FROM cost_rollups c \
             WHERE c.granularity = 'hour' AND c.billing_class IN ('overhead', 'idle') \
               AND ($1::text IS NULL OR c.bucket_start >= $1::text::timestamptz) \
               AND ($2::text IS NULL OR c.bucket_start < $2::text::timestamptz) \
               AND ($3::uuid IS NULL OR (CASE WHEN c.tenant_id = '00000000-0000-0000-0000-000000000000'::uuid \
                                              THEN NULL ELSE c.tenant_id END) = $3)",
        )
        .bind(filter.from.as_deref())
        .bind(filter.to.as_deref())
        .bind(filter.tenant_id.map(|id| id.0))
        .fetch_one(&self.pool)
        .await?;
        cost_totals_from_row(&row)
    }

    /// Loads combined performance series plus current capacity state.
    pub async fn admin_performance_data(
        &self,
        filter: &AdminPerformanceFilter,
    ) -> Result<AdminPerformanceData, StoreError> {
        let bucket_expr = filter.step.map_or_else(
            || "NULL::timestamptz".to_owned(),
            |step| match step {
                AdminReportStep::Hour => {
                    "date_trunc('hour', p.minute AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'".to_owned()
                }
                AdminReportStep::Day => {
                    "date_trunc('day', p.minute AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'".to_owned()
                }
                AdminReportStep::Month => {
                    "date_trunc('month', p.minute AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'".to_owned()
                }
            },
        );
        let bucket_text = format!(
            "to_char(({bucket_expr}) AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')"
        );
        let metrics: Vec<String> = PERFORMANCE_METRICS
            .iter()
            .map(|value| (*value).to_owned())
            .collect();
        let scalar_sql = format!(
            "SELECT {bucket_text} AS bucket_start, service_name, service_role, metric, \
                    labels_key, labels, kind, unit, SUM(count)::bigint AS count, \
                    SUM(sum)::double precision AS total, MIN(min) AS min_value, \
                    MAX(max) AS max_value \
             FROM performance_minute_summaries p \
             WHERE ($1::text IS NULL OR p.minute >= $1::text::timestamptz) \
               AND ($2::text IS NULL OR p.minute < $2::text::timestamptz) \
               AND p.metric = ANY($3::text[]) \
             GROUP BY {bucket_expr}, service_name, service_role, metric, labels_key, \
                      labels, kind, unit \
             ORDER BY {bucket_expr}, metric, service_name, service_role, labels_key"
        );
        let scalar_rows = sqlx::query(sqlx::AssertSqlSafe(scalar_sql))
            .bind(filter.from.as_deref())
            .bind(filter.to.as_deref())
            .bind(&metrics)
            .fetch_all(&self.pool)
            .await?;
        let bucket_sql = format!(
            "SELECT {bucket_text} AS bucket_start, p.service_name, p.service_role, \
                    p.metric, p.labels_key, b.ordinality::bigint AS bucket_index, \
                    SUM(b.value)::bigint AS bucket_count \
             FROM performance_minute_summaries p, \
                  LATERAL unnest(p.bucket_counts) WITH ORDINALITY AS b(value, ordinality) \
             WHERE p.kind = 'histogram' \
               AND ($1::text IS NULL OR p.minute >= $1::text::timestamptz) \
               AND ($2::text IS NULL OR p.minute < $2::text::timestamptz) \
               AND p.metric = ANY($3::text[]) \
             GROUP BY {bucket_expr}, p.service_name, p.service_role, p.metric, \
                      p.labels_key, b.ordinality \
             ORDER BY {bucket_expr}, p.metric, p.service_name, p.service_role, \
                      p.labels_key, b.ordinality"
        );
        let bucket_rows = sqlx::query(sqlx::AssertSqlSafe(bucket_sql))
            .bind(filter.from.as_deref())
            .bind(filter.to.as_deref())
            .bind(&metrics)
            .fetch_all(&self.pool)
            .await?;
        type SeriesKey = (Option<String>, String, String, String, String);
        let mut series: Vec<AdminPerformanceSeries> = Vec::new();
        let mut indexes: BTreeMap<SeriesKey, usize> = BTreeMap::new();
        for row in &scalar_rows {
            let metric: String = row.try_get("metric")?;
            let bounds = sap_telemetry::spec::metric_spec(&metric)
                .map(|spec| spec.bounds.to_vec())
                .unwrap_or_default();
            let labels_value: Value = row.try_get("labels")?;
            let labels: BTreeMap<String, String> =
                serde_json::from_value(labels_value).unwrap_or_default();
            let bucket_start: Option<String> = row.try_get("bucket_start")?;
            let service_name: String = row.try_get("service_name")?;
            let service_role: String = row.try_get("service_role")?;
            let labels_key: String = row.try_get("labels_key")?;
            let key = (
                bucket_start.clone(),
                service_name.clone(),
                service_role.clone(),
                metric.clone(),
                labels_key,
            );
            indexes.insert(key, series.len());
            series.push(AdminPerformanceSeries {
                bucket_start,
                service_name,
                service_role,
                metric,
                kind: row.try_get("kind")?,
                unit: row.try_get("unit")?,
                labels,
                count: row.try_get("count")?,
                total: row.try_get("total")?,
                min: row.try_get("min_value")?,
                max: row.try_get("max_value")?,
                bucket_bounds: bounds.clone(),
                bucket_counts: vec![0; bounds.len() + 1],
            });
        }
        for row in &bucket_rows {
            let bucket_start: Option<String> = row.try_get("bucket_start")?;
            let service_name: String = row.try_get("service_name")?;
            let service_role: String = row.try_get("service_role")?;
            let metric: String = row.try_get("metric")?;
            let labels_key: String = row.try_get("labels_key")?;
            let index: i64 = row.try_get("bucket_index")?;
            let count: i64 = row.try_get("bucket_count")?;
            let key = (bucket_start, service_name, service_role, metric, labels_key);
            if let Some(position) = indexes.get(&key)
                && let Ok(bucket) = usize::try_from(index.saturating_sub(1))
                && let Some(slot) = series[*position].bucket_counts.get_mut(bucket)
            {
                *slot += count;
            }
        }
        let queues = self.queue_depths().await?;
        let machines = self.latest_machine_heartbeats().await?;
        let row = sqlx::query(
            "SELECT count(DISTINCT lease_owner)::bigint AS active_workers, \
                    count(*)::bigint AS active_leases \
             FROM work_items \
             WHERE status = 'leased' AND lease_owner IS NOT NULL",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(AdminPerformanceData {
            series,
            queues,
            machines,
            active_workers: row.try_get("active_workers")?,
            active_leases: row.try_get("active_leases")?,
        })
    }
}

fn cost_totals_from_row(row: &sqlx::postgres::PgRow) -> Result<AdminCostTotals, StoreError> {
    Ok(AdminCostTotals {
        raw_cost_usd: row.try_get("raw_cost_usd")?,
        markup_usd: row.try_get("markup_usd")?,
        tenant_price_usd: row.try_get("tenant_price_usd")?,
        attributed_raw_cost_usd: row.try_get("attributed_raw_cost_usd")?,
        overhead_raw_cost_usd: row.try_get("overhead_raw_cost_usd")?,
        idle_raw_cost_usd: row.try_get("idle_raw_cost_usd")?,
        record_count: row.try_get("record_count")?,
        unpriced_records: row.try_get("unpriced_records")?,
        provisional_records: row.try_get("provisional_records")?,
        estimated_records: row.try_get("estimated_records")?,
    })
}
