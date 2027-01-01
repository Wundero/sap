//! Tenant-scoped usage and cost reporting queries and recording cost finality.

use rust_decimal::Decimal;
use sap_domain::cost::{CostCategory, parse_decimal};
use sap_domain::{AppId, TenantId, USAGE_DIMENSIONS};
use sqlx::{Postgres, QueryBuilder, Row};
use uuid::Uuid;

use crate::{Store, StoreError};

/// Time bucket granularity for grouped usage and cost reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportStep {
    /// One UTC hour.
    Hour,
    /// One UTC day.
    Day,
    /// One UTC calendar month.
    Month,
}

impl ReportStep {
    /// Parses a query parameter step name.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "hour" | "hourly" => Some(Self::Hour),
            "day" | "daily" => Some(Self::Day),
            "month" | "monthly" => Some(Self::Month),
            _ => None,
        }
    }

    /// Returns the stable wire and SQL interval name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hour => "hour",
            Self::Day => "day",
            Self::Month => "month",
        }
    }
}

/// Dimension used to group usage and cost report rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReportGroup {
    /// Time bucket at the requested step.
    Time,
    /// Owning app.
    App,
    /// App-scoped internal user id.
    User,
    /// Recording id.
    Recording,
    /// Usage dimension (usage report) or cost category (cost report).
    ResourceType,
}

impl ReportGroup {
    /// Parses a grouping token.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "time" => Some(Self::Time),
            "app" | "app_id" => Some(Self::App),
            "user" | "user_id" => Some(Self::User),
            "recording" | "recording_id" => Some(Self::Recording),
            "resource_type" | "resource" | "category" | "dimension" => Some(Self::ResourceType),
            _ => None,
        }
    }

    /// Returns the stable wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Time => "time",
            Self::App => "app",
            Self::User => "user",
            Self::Recording => "recording",
            Self::ResourceType => "resource_type",
        }
    }
}

/// Canonical group order used for SQL grouping, ordering, and keyset cursors.
#[must_use]
pub fn canonical_groups(groups: &[ReportGroup]) -> Vec<ReportGroup> {
    let mut ordered = Vec::new();
    for candidate in [
        ReportGroup::Time,
        ReportGroup::App,
        ReportGroup::User,
        ReportGroup::Recording,
        ReportGroup::ResourceType,
    ] {
        if groups.contains(&candidate) {
            ordered.push(candidate);
        }
    }
    if ordered.is_empty() {
        ordered.push(ReportGroup::Time);
    }
    ordered
}

/// Shared bounded filter for a tenant usage or cost report.
#[derive(Debug, Clone)]
pub struct ReportQuery {
    /// Caller tenant id.
    pub tenant_id: TenantId,
    /// Effective app constraint, either the caller app or an optional tenant-admin filter.
    pub app_id: Option<AppId>,
    /// Inclusive lower bound on occurrence time.
    pub from: Option<String>,
    /// Exclusive upper bound on occurrence time.
    pub to: Option<String>,
    /// Inclusive lower bound on recorded time (used to find late adjustments).
    pub recorded_from: Option<String>,
    /// Exclusive upper bound on recorded time.
    pub recorded_to: Option<String>,
    /// Filter to one app-scoped internal user id.
    pub user_id: Option<Uuid>,
    /// Filter to one app-scoped user reference (matched only within its app).
    pub user_reference: Option<String>,
    /// Filter to one recording id.
    pub recording_id: Option<Uuid>,
    /// Filter to a usage dimension or cost category.
    pub resource_type: Option<String>,
    /// Optional metered operation filter.
    pub operation: Option<String>,
    /// Return only signed adjustments/corrections.
    pub adjustments_only: bool,
    /// Time bucket step.
    pub step: ReportStep,
    /// Requested grouping dimensions.
    pub group_by: Vec<ReportGroup>,
    /// Decoded keyset cursor values from the previous page.
    pub after: Option<Vec<String>>,
    /// Page size.
    pub limit: u32,
}

/// One page of grouped report rows plus keyset values for the next page.
#[derive(Debug, Clone)]
pub struct ReportPage<T> {
    /// Returned rows.
    pub rows: Vec<T>,
    /// Keyset values for the next page when more rows exist.
    pub next: Option<Vec<String>>,
}

/// One grouped row from the tenant usage report.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageReportRow {
    /// Time bucket start when grouped by time.
    pub bucket_start: Option<String>,
    /// Owning app when grouped by app.
    pub app_id: Option<Uuid>,
    /// App-scoped internal user id when grouped by user.
    pub user_id: Option<Uuid>,
    /// App-scoped user reference when grouped by user.
    pub user_reference: Option<String>,
    /// Recording id when grouped by recording.
    pub recording_id: Option<Uuid>,
    /// Usage dimension when grouped by resource type.
    pub resource_type: Option<String>,
    /// Net usage quantity including corrections.
    pub quantity: f64,
    /// Signed correction quantity included in `quantity`.
    pub adjustment_quantity: f64,
    /// Number of correction rows included.
    pub adjustments_count: i64,
    /// Whether any included row was an estimate.
    pub estimated: bool,
    /// Latest recorded-at timestamp in the group.
    pub latest_recorded_at: Option<String>,
}

/// One grouped row from the tenant cost report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CostReportRow {
    /// Time bucket start when grouped by time.
    pub bucket_start: Option<String>,
    /// Owning app when grouped by app.
    pub app_id: Option<Uuid>,
    /// App-scoped internal user id when grouped by user.
    pub user_id: Option<Uuid>,
    /// App-scoped user reference when grouped by user.
    pub user_reference: Option<String>,
    /// Recording id when grouped by recording.
    pub recording_id: Option<Uuid>,
    /// Cost category when grouped by resource type.
    pub resource_type: Option<String>,
    /// Summed quantity.
    pub quantity: Decimal,
    /// Tenant price including markup, including signed adjustments.
    pub amount_usd: Decimal,
    /// Signed tenant-price adjustments included in `amount_usd`.
    pub adjustments_usd: Decimal,
    /// Number of adjustment rows included.
    pub adjustments_count: i64,
    /// Whether any included cost row is provisional.
    pub provisional: bool,
    /// Whether any included cost row is unpriced.
    pub unpriced: bool,
    /// Latest recorded-at timestamp in the group.
    pub latest_recorded_at: Option<String>,
}

/// Current billing status for one recording's tenant cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingCostStatus {
    /// Costs are missing, estimated, or include an unpriced line.
    Provisional,
    /// Every cost line is final and no adjustment exists.
    Final,
    /// At least one correction adjustment was appended after the original costs.
    Adjusted,
}

impl RecordingCostStatus {
    /// Returns the stable wire status name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Provisional => "provisional",
            Self::Final => "final",
            Self::Adjusted => "adjusted",
        }
    }
}

/// One append-only adjustment attached to a recording's cost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingCostAdjustment {
    /// Original occurrence time of the corrected usage.
    pub occurred_at: String,
    /// Time the adjustment row was recorded.
    pub recorded_at: String,
    /// Signed tenant price including markup.
    pub amount_usd: Decimal,
    /// Operator-provided correction reason.
    pub reason: String,
    /// Cost category of the adjustment.
    pub resource_type: String,
}

/// Tenant-visible cost summary for one recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingCostRecord {
    /// Recording identifier.
    pub recording_id: Uuid,
    /// Current finality status.
    pub status: RecordingCostStatus,
    /// Total tenant price including markup and signed adjustments.
    pub amount_usd: Decimal,
    /// Tenant price of the original cost rows, excluding adjustments.
    pub original_amount_usd: Decimal,
    /// Signed tenant price of the adjustment rows.
    pub adjustment_amount_usd: Decimal,
    /// Whether any line is unpriced.
    pub unpriced: bool,
    /// Append-only adjustments in recorded order.
    pub adjustments: Vec<RecordingCostAdjustment>,
    /// Latest recorded-at timestamp for any included row.
    pub latest_recorded_at: Option<String>,
}

impl Store {
    /// Returns grouped tenant-billable usage rows bounded to the provided scope.
    pub async fn usage_report(
        &self,
        query: &ReportQuery,
    ) -> Result<ReportPage<UsageReportRow>, StoreError> {
        let groups = canonical_groups(&query.group_by);
        let mut select = Vec::new();
        let mut group_by = Vec::new();
        if groups.contains(&ReportGroup::Time) {
            let bucket = format!(
                r#"to_char(date_trunc('{}', ur.occurred_at AT TIME ZONE 'UTC') AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')"#,
                query.step.as_str()
            );
            select.push(format!("{bucket} AS bucket_start"));
            group_by.push(bucket);
        } else {
            select.push("NULL::text AS bucket_start".into());
        }
        if groups.contains(&ReportGroup::App) {
            select.push("ur.app_id AS app_id".into());
            group_by.push("ur.app_id".into());
        } else {
            select.push("NULL::uuid AS app_id".into());
        }
        if groups.contains(&ReportGroup::User) {
            select.push("ur.app_user_id AS user_id".into());
            select.push("p.external_ref AS user_reference".into());
            group_by.push("ur.app_user_id".into());
            group_by.push("p.external_ref".into());
        } else {
            select.push("NULL::uuid AS user_id".into());
            select.push("NULL::text AS user_reference".into());
        }
        if groups.contains(&ReportGroup::Recording) {
            select.push("ur.recording_id AS recording_id".into());
            group_by.push("ur.recording_id".into());
        } else {
            select.push("NULL::uuid AS recording_id".into());
        }
        if groups.contains(&ReportGroup::ResourceType) {
            select.push("ur.dimension AS resource_type".into());
            group_by.push("ur.dimension".into());
        } else {
            select.push("NULL::text AS resource_type".into());
        }
        select.extend([
            "COALESCE(SUM(ur.amount), 0::double precision)::double precision AS quantity".into(),
            "COALESCE(SUM(CASE WHEN ur.entry_kind = 'correction' THEN ur.amount ELSE 0::double precision END), 0::double precision)::double precision AS adjustment_quantity".into(),
            "COUNT(*) FILTER (WHERE ur.entry_kind = 'correction')::bigint AS adjustments_count".into(),
            "COALESCE(BOOL_OR(ur.quality = 'estimated'), false) AS estimated".into(),
            r#"to_char(MAX(ur.recorded_at) AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS latest_recorded_at"#.into(),
        ]);

        let mut qb = QueryBuilder::<Postgres>::new(
            "SELECT g.bucket_start, g.app_id, g.user_id, g.user_reference, g.recording_id, g.resource_type, g.quantity, g.adjustment_quantity, g.adjustments_count, g.estimated, g.latest_recorded_at FROM (SELECT ",
        );
        qb.push(select.join(", "));
        qb.push(
            " FROM usage_records ur LEFT JOIN principals p \
              ON p.id = ur.app_user_id AND p.kind = 'user' AND p.app_id = ur.app_id \
              WHERE ur.tenant_id = ",
        );
        qb.push_bind(query.tenant_id.0);
        qb.push(" AND ur.billable = true");
        push_common_filters(&mut qb, query, "ur", "p");
        if query.adjustments_only {
            qb.push(" AND ur.entry_kind = 'correction'");
        }
        qb.push(" GROUP BY ");
        qb.push(group_by.join(", "));
        qb.push(") AS g");
        let key_exprs = sort_key_expressions(&groups);
        push_cursor_and_order(&mut qb, &groups, &key_exprs, query)?;
        let fetch_limit = i64::from(query.limit.max(1)) + 1;
        qb.push(" LIMIT ");
        qb.push_bind(fetch_limit);
        let rows = qb.build().fetch_all(&self.pool).await?;
        let mut parsed = rows
            .iter()
            .map(usage_row_from_row)
            .collect::<Result<Vec<_>, StoreError>>()?;
        let next = take_next(&mut parsed, query.limit, |row| {
            sort_key_values(
                &groups,
                row.bucket_start.as_deref(),
                row.app_id,
                row.user_id,
                row.recording_id,
                row.resource_type.as_deref(),
            )
        });
        Ok(ReportPage { rows: parsed, next })
    }

    /// Returns grouped tenant-visible cost rows bounded to the provided scope.
    pub async fn cost_report(
        &self,
        query: &ReportQuery,
    ) -> Result<ReportPage<CostReportRow>, StoreError> {
        let groups = canonical_groups(&query.group_by);
        let mut select = Vec::new();
        let mut group_by = Vec::new();
        if groups.contains(&ReportGroup::Time) {
            let bucket = format!(
                r#"to_char(date_trunc('{}', cr.occurred_at AT TIME ZONE 'UTC') AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')"#,
                query.step.as_str()
            );
            select.push(format!("{bucket} AS bucket_start"));
            group_by.push(bucket);
        } else {
            select.push("NULL::text AS bucket_start".into());
        }
        if groups.contains(&ReportGroup::App) {
            select.push("cr.app_id AS app_id".into());
            group_by.push("cr.app_id".into());
        } else {
            select.push("NULL::uuid AS app_id".into());
        }
        if groups.contains(&ReportGroup::User) {
            select.push("cr.app_user_id AS user_id".into());
            select.push("p.external_ref AS user_reference".into());
            group_by.push("cr.app_user_id".into());
            group_by.push("p.external_ref".into());
        } else {
            select.push("NULL::uuid AS user_id".into());
            select.push("NULL::text AS user_reference".into());
        }
        if groups.contains(&ReportGroup::Recording) {
            select.push("cr.recording_id AS recording_id".into());
            group_by.push("cr.recording_id".into());
        } else {
            select.push("NULL::uuid AS recording_id".into());
        }
        if groups.contains(&ReportGroup::ResourceType) {
            select.push("cr.category AS resource_type".into());
            group_by.push("cr.category".into());
        } else {
            select.push("NULL::text AS resource_type".into());
        }
        select.extend([
            "COALESCE(SUM(cr.quantity), 0)::text AS quantity".into(),
            "COALESCE(SUM(cr.tenant_price_usd), 0)::text AS amount_usd".into(),
            "COALESCE(SUM(CASE WHEN cr.entry_kind = 'adjustment' THEN cr.tenant_price_usd ELSE 0 END), 0)::text AS adjustments_usd".into(),
            "COUNT(*) FILTER (WHERE cr.entry_kind = 'adjustment')::bigint AS adjustments_count".into(),
            "COALESCE(BOOL_OR(cr.finality = 'provisional'), false) AS provisional".into(),
            "COALESCE(BOOL_OR(NOT cr.priced), false) AS unpriced".into(),
            r#"to_char(MAX(cr.recorded_at) AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS latest_recorded_at"#.into(),
        ]);

        let mut qb = QueryBuilder::<Postgres>::new(
            "SELECT g.bucket_start, g.app_id, g.user_id, g.user_reference, g.recording_id, g.resource_type, g.quantity, g.amount_usd, g.adjustments_usd, g.adjustments_count, g.provisional, g.unpriced, g.latest_recorded_at FROM (SELECT ",
        );
        qb.push(select.join(", "));
        qb.push(
            " FROM cost_records cr LEFT JOIN principals p \
              ON p.id = cr.app_user_id AND p.kind = 'user' AND p.app_id = cr.app_id \
              WHERE cr.tenant_id = ",
        );
        qb.push_bind(query.tenant_id.0);
        qb.push(" AND cr.billing_class = 'attributed' AND NOT cr.admin_only");
        if let Some(app_id) = query.app_id {
            qb.push(" AND cr.app_id = ");
            qb.push_bind(app_id.0);
        }
        if let Some(from) = &query.from {
            qb.push(" AND cr.occurred_at >= ");
            qb.push_bind(from.clone());
            qb.push("::timestamptz");
        }
        if let Some(to) = &query.to {
            qb.push(" AND cr.occurred_at < ");
            qb.push_bind(to.clone());
            qb.push("::timestamptz");
        }
        if let Some(recorded_from) = &query.recorded_from {
            qb.push(" AND cr.recorded_at >= ");
            qb.push_bind(recorded_from.clone());
            qb.push("::timestamptz");
        }
        if let Some(recorded_to) = &query.recorded_to {
            qb.push(" AND cr.recorded_at < ");
            qb.push_bind(recorded_to.clone());
            qb.push("::timestamptz");
        }
        if let Some(user_id) = query.user_id {
            qb.push(" AND cr.app_user_id = ");
            qb.push_bind(user_id);
        }
        if let Some(user_reference) = &query.user_reference {
            qb.push(" AND p.external_ref = ");
            qb.push_bind(user_reference.clone());
        }
        if let Some(recording_id) = query.recording_id {
            qb.push(" AND cr.recording_id = ");
            qb.push_bind(recording_id);
        }
        if let Some(resource_type) = &query.resource_type {
            qb.push(" AND (cr.category = ");
            qb.push_bind(resource_type.clone());
            qb.push(" OR cr.dimension = ");
            qb.push_bind(resource_type.clone());
            qb.push(")");
        }
        if let Some(operation) = &query.operation {
            qb.push(" AND cr.operation = ");
            qb.push_bind(operation.clone());
        }
        if query.adjustments_only {
            qb.push(" AND cr.entry_kind = 'adjustment'");
        }
        qb.push(" GROUP BY ");
        qb.push(group_by.join(", "));
        qb.push(") AS g");
        let key_exprs = sort_key_expressions(&groups);
        push_cursor_and_order(&mut qb, &groups, &key_exprs, query)?;
        let fetch_limit = i64::from(query.limit.max(1)) + 1;
        qb.push(" LIMIT ");
        qb.push_bind(fetch_limit);
        let rows = qb.build().fetch_all(&self.pool).await?;
        let mut parsed = rows
            .iter()
            .map(cost_row_from_row)
            .collect::<Result<Vec<_>, StoreError>>()?;
        let next = take_next(&mut parsed, query.limit, |row| {
            sort_key_values(
                &groups,
                row.bucket_start.as_deref(),
                row.app_id,
                row.user_id,
                row.recording_id,
                row.resource_type.as_deref(),
            )
        });
        Ok(ReportPage { rows: parsed, next })
    }

    /// Returns tenant-visible cost finality and adjustments for one recording.
    ///
    /// Returns `None` when neither the recording nor any billing row exists in
    /// the caller's tenant/app scope.
    pub async fn recording_cost(
        &self,
        tenant_id: TenantId,
        app_id: Option<AppId>,
        recording_id: Uuid,
    ) -> Result<Option<RecordingCostRecord>, StoreError> {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM recordings \
                 WHERE id = $1 AND tenant_id = $2 AND ($3::uuid IS NULL OR app_id = $3)) \
                OR EXISTS (SELECT 1 FROM cost_records \
                 WHERE recording_id = $1 AND tenant_id = $2 \
                   AND ($3::uuid IS NULL OR app_id = $3)) \
                OR EXISTS (SELECT 1 FROM usage_records \
                 WHERE recording_id = $1 AND tenant_id = $2 \
                   AND ($3::uuid IS NULL OR app_id = $3))",
        )
        .bind(recording_id)
        .bind(tenant_id.0)
        .bind(app_id.map(|app| app.0))
        .fetch_one(&self.pool)
        .await?;
        if !exists {
            return Ok(None);
        }
        let rows = sqlx::query(
            "SELECT entry_kind, adjustment_reason, \
                to_char(occurred_at AT TIME ZONE 'UTC', \
                    'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS occurred_at, \
                to_char(recorded_at AT TIME ZONE 'UTC', \
                    'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS recorded_at, \
                category, tenant_price_usd::text AS tenant_price_usd, finality, priced \
             FROM cost_records \
             WHERE recording_id = $1 AND tenant_id = $2 \
               AND ($3::uuid IS NULL OR app_id = $3) \
               AND billing_class = 'attributed' AND NOT admin_only \
             ORDER BY recorded_at, id",
        )
        .bind(recording_id)
        .bind(tenant_id.0)
        .bind(app_id.map(|app| app.0))
        .fetch_all(&self.pool)
        .await?;

        let mut amount = Decimal::ZERO;
        let mut original = Decimal::ZERO;
        let mut adjustment = Decimal::ZERO;
        let mut unpriced = false;
        let mut provisional = false;
        let mut has_adjustment = false;
        let mut latest_recorded_at = None;
        let mut adjustments = Vec::new();
        for row in &rows {
            let entry_kind: String = row.try_get("entry_kind")?;
            let reason: Option<String> = row.try_get("adjustment_reason")?;
            let occurred_at: String = row.try_get("occurred_at")?;
            let recorded_at: String = row.try_get("recorded_at")?;
            let category: String = row.try_get("category")?;
            let tenant_price = decimal_from_text(
                &row.try_get::<String, _>("tenant_price_usd")?,
                "tenant_price_usd",
            )?;
            let finality: String = row.try_get("finality")?;
            let priced: bool = row.try_get("priced")?;
            amount += tenant_price;
            unpriced |= !priced;
            if finality == "provisional" {
                provisional = true;
            }
            latest_recorded_at = Some(recorded_at.clone());
            if entry_kind == "adjustment" {
                has_adjustment = true;
                adjustment += tenant_price;
                adjustments.push(RecordingCostAdjustment {
                    occurred_at,
                    recorded_at,
                    amount_usd: tenant_price,
                    reason: reason.unwrap_or_else(|| "adjustment".into()),
                    resource_type: category,
                });
            } else {
                original += tenant_price;
            }
        }
        let status = if rows.is_empty() || provisional {
            RecordingCostStatus::Provisional
        } else if has_adjustment {
            RecordingCostStatus::Adjusted
        } else {
            RecordingCostStatus::Final
        };
        Ok(Some(RecordingCostRecord {
            recording_id,
            status,
            amount_usd: amount,
            original_amount_usd: original,
            adjustment_amount_usd: adjustment,
            unpriced,
            adjustments,
            latest_recorded_at,
        }))
    }

    /// Returns whether a cost category or usage dimension is a valid reporting
    /// resource type value.
    #[must_use]
    pub fn valid_report_resource_type(value: &str) -> bool {
        CostCategory::parse(value).is_some() || USAGE_DIMENSIONS.contains(&value)
    }
}

fn push_common_filters(
    qb: &mut QueryBuilder<Postgres>,
    query: &ReportQuery,
    record_alias: &str,
    principal_alias: &str,
) {
    if let Some(app_id) = query.app_id {
        qb.push(format!(" AND {record_alias}.app_id = "));
        qb.push_bind(app_id.0);
    }
    if let Some(from) = &query.from {
        qb.push(format!(" AND {record_alias}.occurred_at >= "));
        qb.push_bind(from.clone());
        qb.push("::timestamptz");
    }
    if let Some(to) = &query.to {
        qb.push(format!(" AND {record_alias}.occurred_at < "));
        qb.push_bind(to.clone());
        qb.push("::timestamptz");
    }
    if let Some(recorded_from) = &query.recorded_from {
        qb.push(format!(" AND {record_alias}.recorded_at >= "));
        qb.push_bind(recorded_from.clone());
        qb.push("::timestamptz");
    }
    if let Some(recorded_to) = &query.recorded_to {
        qb.push(format!(" AND {record_alias}.recorded_at < "));
        qb.push_bind(recorded_to.clone());
        qb.push("::timestamptz");
    }
    if let Some(user_id) = query.user_id {
        qb.push(format!(" AND {record_alias}.app_user_id = "));
        qb.push_bind(user_id);
    }
    if let Some(user_reference) = &query.user_reference {
        qb.push(format!(" AND {principal_alias}.external_ref = "));
        qb.push_bind(user_reference.clone());
    }
    if let Some(recording_id) = query.recording_id {
        qb.push(format!(" AND {record_alias}.recording_id = "));
        qb.push_bind(recording_id);
    }
    if let Some(resource_type) = &query.resource_type {
        qb.push(format!(" AND {record_alias}.dimension = "));
        qb.push_bind(resource_type.clone());
    }
    if let Some(operation) = &query.operation {
        qb.push(format!(" AND {record_alias}.operation = "));
        qb.push_bind(operation.clone());
    }
}

fn sort_key_expressions(groups: &[ReportGroup]) -> Vec<String> {
    groups
        .iter()
        .map(|group| match group {
            ReportGroup::Time => "COALESCE(g.bucket_start, '')".into(),
            ReportGroup::App => "COALESCE(g.app_id::text, '')".into(),
            ReportGroup::User => "COALESCE(g.user_id::text, '')".into(),
            ReportGroup::Recording => "COALESCE(g.recording_id::text, '')".into(),
            ReportGroup::ResourceType => "COALESCE(g.resource_type, '')".into(),
        })
        .collect()
}

fn push_cursor_and_order(
    qb: &mut QueryBuilder<Postgres>,
    _groups: &[ReportGroup],
    key_exprs: &[String],
    query: &ReportQuery,
) -> Result<(), StoreError> {
    if let Some(after) = &query.after {
        if after.len() != key_exprs.len() {
            return Err(StoreError::Validation("invalid report cursor".into()));
        }
        qb.push(" WHERE (");
        qb.push(key_exprs.join(", "));
        qb.push(") > (");
        for (index, value) in after.iter().enumerate() {
            if index > 0 {
                qb.push(", ");
            }
            qb.push_bind(value.clone());
        }
        qb.push("::text)");
    }
    qb.push(" ORDER BY ");
    qb.push(key_exprs.join(", "));
    Ok(())
}

fn take_next<T>(
    rows: &mut Vec<T>,
    limit: u32,
    keys_for: impl Fn(&T) -> Vec<String>,
) -> Option<Vec<String>> {
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    if rows.len() <= limit {
        return None;
    }
    rows.truncate(limit);
    rows.last().map(&keys_for)
}

fn sort_key_values(
    groups: &[ReportGroup],
    bucket_start: Option<&str>,
    app_id: Option<Uuid>,
    user_id: Option<Uuid>,
    recording_id: Option<Uuid>,
    resource_type: Option<&str>,
) -> Vec<String> {
    groups
        .iter()
        .map(|group| match group {
            ReportGroup::Time => bucket_start.unwrap_or_default().to_owned(),
            ReportGroup::App => app_id.map(|value| value.to_string()).unwrap_or_default(),
            ReportGroup::User => user_id.map(|value| value.to_string()).unwrap_or_default(),
            ReportGroup::Recording => recording_id
                .map(|value| value.to_string())
                .unwrap_or_default(),
            ReportGroup::ResourceType => resource_type.unwrap_or_default().to_owned(),
        })
        .collect()
}

fn usage_row_from_row(row: &sqlx::postgres::PgRow) -> Result<UsageReportRow, StoreError> {
    Ok(UsageReportRow {
        bucket_start: row.try_get("bucket_start")?,
        app_id: row.try_get("app_id")?,
        user_id: row.try_get("user_id")?,
        user_reference: row.try_get("user_reference")?,
        recording_id: row.try_get("recording_id")?,
        resource_type: row.try_get("resource_type")?,
        quantity: row.try_get("quantity")?,
        adjustment_quantity: row.try_get("adjustment_quantity")?,
        adjustments_count: row.try_get("adjustments_count")?,
        estimated: row.try_get("estimated")?,
        latest_recorded_at: row.try_get("latest_recorded_at")?,
    })
}

fn cost_row_from_row(row: &sqlx::postgres::PgRow) -> Result<CostReportRow, StoreError> {
    Ok(CostReportRow {
        bucket_start: row.try_get("bucket_start")?,
        app_id: row.try_get("app_id")?,
        user_id: row.try_get("user_id")?,
        user_reference: row.try_get("user_reference")?,
        recording_id: row.try_get("recording_id")?,
        resource_type: row.try_get("resource_type")?,
        quantity: decimal_from_text(&row.try_get::<String, _>("quantity")?, "quantity")?,
        amount_usd: decimal_from_text(&row.try_get::<String, _>("amount_usd")?, "amount_usd")?,
        adjustments_usd: decimal_from_text(
            &row.try_get::<String, _>("adjustments_usd")?,
            "adjustments_usd",
        )?,
        adjustments_count: row.try_get("adjustments_count")?,
        provisional: row.try_get("provisional")?,
        unpriced: row.try_get("unpriced")?,
        latest_recorded_at: row.try_get("latest_recorded_at")?,
    })
}

fn decimal_from_text(text: &str, field: &str) -> Result<Decimal, StoreError> {
    parse_decimal(text).map_err(|error| StoreError::InvalidData(format!("{field}: {error}")))
}
