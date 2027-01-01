//! Cost facts, price/markup history, audited recalculation, and AWS price cache.

use rust_decimal::Decimal;
use sap_domain::cost::{
    AwsInstanceRate, AwsRateOrigin, CostBillingClass, CostUsageInput, MachineContext,
    MachineCostReconciliation, PriceBook, PriceSource, PricingEngine, parse_decimal,
    reconcile_machine_cost, usage_decimal,
};
use sap_domain::{PrincipalId, TenantId};
use serde_json::{Value, json};
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use crate::ledger::SHARED_OVERHEAD_TENANT_ID;
use crate::{Store, StoreError};

const PRICE_SCOPE_KINDS: &[&str] = &[
    "machine",
    "group",
    "storage",
    "request",
    "network",
    "email",
    "external_service",
    "operation",
];

const MACHINE_UNITS: &[&str] = &[
    "usd_per_vcpu_hour",
    "usd_per_gb_hour",
    "usd_per_gpu_hour",
    "whole_usd_per_hour",
    "usd_per_compute_hour",
    "gpu_share",
];
const STORAGE_UNITS: &[&str] = &[
    "usd_per_gb_month",
    "usd_per_request_write",
    "usd_per_request_read",
    "usd_per_request_list",
];
const REQUEST_UNITS: &[&str] = &["usd_per_write", "usd_per_read", "usd_per_list"];
const NETWORK_UNITS: &[&str] = &[
    "usd_per_gb_internet_in",
    "usd_per_gb_internet_out",
    "usd_per_gb_same_region_in",
    "usd_per_gb_same_region_out",
    "usd_per_gb_other_region_in",
    "usd_per_gb_other_region_out",
];
const EXTERNAL_UNITS: &[&str] = &["usd_per_unit", "usd_per_token"];

/// One tenant markup history record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CostMarkupRecord {
    /// Row identifier.
    pub id: i64,
    /// Tenant the markup applies to.
    pub tenant_id: TenantId,
    /// Markup percent (`0` = no markup).
    pub markup_percent: Decimal,
    /// RFC 3339 UTC time from which the markup applies.
    pub effective_from: String,
    /// Operator reason.
    pub reason: String,
    /// Acting principal, when known.
    pub actor_principal_id: Option<PrincipalId>,
}

/// Result of an explicit audited cost recalculation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CostRecalculation {
    /// Recalculation run identifier.
    pub id: i64,
    /// Reason supplied by the operator.
    pub reason: String,
    /// Usage records processed.
    pub records_processed: u64,
    /// Adjustment (and newly generated) cost rows written.
    pub adjustments_written: u64,
}

/// Result of an idempotent cost generation pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CostGeneration {
    /// Usage records examined.
    pub usage_records: u64,
    /// New cost rows written.
    pub cost_records: u64,
}

/// Result of machine hour cost reconciliation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineCostReconciliationResult {
    /// Machine id.
    pub machine_id: String,
    /// Reconciled hour start.
    pub hour_start: String,
    /// Machine price source.
    pub price_source: PriceSource,
    /// Machine reconciliation values.
    pub reconciliation: MachineCostReconciliation,
    /// Idle cost rows written or updated.
    pub idle_lines: u64,
}

struct UsageRow {
    id: i64,
    occurred_at: String,
    tenant_id: Uuid,
    app_id: Option<Uuid>,
    app_user_id: Option<Uuid>,
    recording_id: Option<Uuid>,
    resource_kind: Option<String>,
    resource_id: Option<Uuid>,
    operation: String,
    dimension: String,
    amount: f64,
    quality: String,
    billable: bool,
    overhead_cause: Option<String>,
    machine: Option<String>,
    stage: Option<String>,
    destination: Option<String>,
    network_class: Option<String>,
    request_type: Option<String>,
    direction: Option<String>,
    model: Option<String>,
}

impl UsageRow {
    fn from_row(row: &sqlx::postgres::PgRow) -> Result<Self, StoreError> {
        Ok(Self {
            id: row.try_get("id")?,
            occurred_at: row.try_get("occurred_at")?,
            tenant_id: row.try_get("tenant_id")?,
            app_id: row.try_get("app_id")?,
            app_user_id: row.try_get("app_user_id")?,
            recording_id: row.try_get("recording_id")?,
            resource_kind: row.try_get("resource_kind")?,
            resource_id: row.try_get("resource_id")?,
            operation: row.try_get("operation")?,
            dimension: row.try_get("dimension")?,
            amount: row.try_get("amount")?,
            quality: row.try_get("quality")?,
            billable: row.try_get("billable")?,
            overhead_cause: row.try_get("overhead_cause")?,
            machine: row.try_get("machine")?,
            stage: row.try_get("stage")?,
            destination: row.try_get("destination")?,
            network_class: row.try_get("network_class")?,
            request_type: row.try_get("request_type")?,
            direction: row.try_get("direction")?,
            model: row.try_get("model")?,
        })
    }
}

struct ExistingCostRow {
    id: i64,
    operation: String,
    dimension: String,
    category: sap_domain::cost::CostCategory,
    billing_class: CostBillingClass,
    admin_only: bool,
    quantity: Decimal,
    unit: sap_domain::cost::CostUnit,
    unit_price_usd: Decimal,
    raw_cost_usd: Decimal,
    markup_percent: Decimal,
    markup_usd: Decimal,
    tenant_price_usd: Decimal,
    price_source: PriceSource,
    priced: bool,
    unpriced_reason: Option<String>,
    price_snapshot: Value,
}

fn decimal_from_text(text: &str, field: &str) -> Result<Decimal, StoreError> {
    parse_decimal(text).map_err(|error| StoreError::InvalidData(format!("{field}: {error}")))
}

fn decimal_bind(value: Decimal) -> String {
    value.normalize().to_string()
}

impl Store {
    /// Inserts an operator price override effective from a time and audits it.
    #[allow(clippy::too_many_arguments)]
    pub async fn set_cost_price_override(
        &self,
        actor: PrincipalId,
        scope_kind: &str,
        scope_key: &str,
        unit: &str,
        price_usd: Decimal,
        effective_from: Option<&str>,
        reason: &str,
    ) -> Result<i64, StoreError> {
        if !PRICE_SCOPE_KINDS.contains(&scope_kind) {
            return Err(StoreError::Validation(format!(
                "unknown cost price scope kind '{scope_kind}'"
            )));
        }
        validate_price_unit(scope_kind, unit)?;
        let scope_key = scope_key.trim();
        if scope_key.is_empty() || scope_key.chars().count() > 256 {
            return Err(StoreError::Validation(
                "cost price scope key must contain 1 to 256 characters".into(),
            ));
        }
        if price_usd < Decimal::ZERO {
            return Err(StoreError::Validation(
                "cost price must not be negative".into(),
            ));
        }
        validate_reason(reason)?;
        let mut tx = self.pool.begin().await?;
        let old_price: Option<String> = sqlx::query_scalar(
            "SELECT price_usd::text FROM cost_price_overrides \
             WHERE scope_kind = $1 AND scope_key = $2 AND unit = $3 \
               AND effective_from <= COALESCE($4::timestamptz, now()) \
             ORDER BY effective_from DESC, id DESC LIMIT 1",
        )
        .bind(scope_kind)
        .bind(scope_key)
        .bind(unit)
        .bind(effective_from)
        .fetch_optional(&mut *tx)
        .await?;
        let row = sqlx::query(
            "INSERT INTO cost_price_overrides \
             (scope_kind, scope_key, unit, price_usd, effective_from, reason, actor_principal_id) \
             VALUES ($1, $2, $3, $4::numeric, COALESCE($5::timestamptz, now()), $6, $7) \
             RETURNING id, \
               to_char(effective_from AT TIME ZONE 'UTC', \
                 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS effective_from",
        )
        .bind(scope_kind)
        .bind(scope_key)
        .bind(unit)
        .bind(decimal_bind(price_usd))
        .bind(effective_from)
        .bind(reason)
        .bind(actor.0)
        .fetch_one(&mut *tx)
        .await?;
        let id: i64 = row.try_get("id")?;
        let effective: String = row.try_get("effective_from")?;
        sqlx::query(
            "INSERT INTO admin_audit \
             (actor_principal_id, action, target_type, target_id, details) \
             VALUES ($1, 'costs.price.set', 'cost_price_override', $2, $3)",
        )
        .bind(actor.0)
        .bind(id.to_string())
        .bind(json!({
            "scope_kind": scope_kind,
            "scope_key": scope_key,
            "unit": unit,
            "previous_price_usd": old_price,
            "price_usd": decimal_bind(price_usd),
            "effective_from": effective,
            "reason": reason,
        }))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Sets a tenant markup effective from a time and audits the change.
    pub async fn set_tenant_markup(
        &self,
        actor: PrincipalId,
        tenant_id: TenantId,
        markup_percent: Decimal,
        effective_from: Option<&str>,
        reason: &str,
    ) -> Result<CostMarkupRecord, StoreError> {
        if markup_percent < Decimal::ZERO {
            return Err(StoreError::Validation(
                "tenant markup percent must not be negative".into(),
            ));
        }
        validate_reason(reason)?;
        let mut tx = self.pool.begin().await?;
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM tenants WHERE id = $1)")
                .bind(tenant_id.0)
                .fetch_one(&mut *tx)
                .await?;
        if !exists {
            return Err(StoreError::NotFound("tenant not found".into()));
        }
        let previous: Option<String> = sqlx::query_scalar(
            "SELECT markup_percent::text FROM cost_markups \
             WHERE tenant_id = $1 AND effective_from <= COALESCE($2::timestamptz, now()) \
             ORDER BY effective_from DESC, id DESC LIMIT 1",
        )
        .bind(tenant_id.0)
        .bind(effective_from)
        .fetch_optional(&mut *tx)
        .await?;
        let row = sqlx::query(
            "INSERT INTO cost_markups \
             (tenant_id, markup_percent, effective_from, reason, actor_principal_id) \
             VALUES ($1, $2::numeric, COALESCE($3::timestamptz, now()), $4, $5) \
             RETURNING id, \
               to_char(effective_from AT TIME ZONE 'UTC', \
                 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS effective_from",
        )
        .bind(tenant_id.0)
        .bind(decimal_bind(markup_percent))
        .bind(effective_from)
        .bind(reason)
        .bind(actor.0)
        .fetch_one(&mut *tx)
        .await?;
        let id: i64 = row.try_get("id")?;
        let effective: String = row.try_get("effective_from")?;
        sqlx::query(
            "INSERT INTO admin_audit \
             (actor_principal_id, action, target_type, target_id, details) \
             VALUES ($1, 'costs.markup.set', 'tenant', $2, $3)",
        )
        .bind(actor.0)
        .bind(tenant_id.0.to_string())
        .bind(json!({
            "previous_markup_percent": previous,
            "markup_percent": decimal_bind(markup_percent),
            "effective_from": effective,
            "reason": reason,
        }))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(CostMarkupRecord {
            id,
            tenant_id,
            markup_percent,
            effective_from: effective,
            reason: reason.to_owned(),
            actor_principal_id: Some(actor),
        })
    }

    /// Returns the tenant markup effective at a time, defaulting to 0%.
    pub async fn tenant_markup_at(
        &self,
        tenant_id: TenantId,
        at: Option<&str>,
    ) -> Result<Decimal, StoreError> {
        let text: Option<String> = sqlx::query_scalar(
            "SELECT markup_percent::text FROM cost_markups \
             WHERE tenant_id = $1 AND effective_from <= COALESCE($2::timestamptz, now()) \
             ORDER BY effective_from DESC, id DESC LIMIT 1",
        )
        .bind(tenant_id.0)
        .bind(at)
        .fetch_optional(&self.pool)
        .await?;
        text.as_deref()
            .map(|value| decimal_from_text(value, "markup_percent"))
            .transpose()
            .map(|value| value.unwrap_or(Decimal::ZERO))
    }

    /// Returns a tenant's markup history in chronological order.
    pub async fn tenant_markup_history(
        &self,
        tenant_id: TenantId,
    ) -> Result<Vec<CostMarkupRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, tenant_id, markup_percent::text AS markup_percent, \
                    to_char(effective_from AT TIME ZONE 'UTC', \
                      'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS effective_from, \
                    reason, actor_principal_id \
             FROM cost_markups WHERE tenant_id = $1 \
             ORDER BY effective_from, id",
        )
        .bind(tenant_id.0)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(CostMarkupRecord {
                    id: row.try_get("id")?,
                    tenant_id: TenantId(row.try_get("tenant_id")?),
                    markup_percent: decimal_from_text(
                        &row.try_get::<String, _>("markup_percent")?,
                        "markup_percent",
                    )?,
                    effective_from: row.try_get("effective_from")?,
                    reason: row.try_get("reason")?,
                    actor_principal_id: row
                        .try_get::<Option<Uuid>, _>("actor_principal_id")?
                        .map(PrincipalId),
                })
            })
            .collect()
    }

    /// Merges database price overrides effective at a time onto a base price book.
    pub async fn effective_price_book(
        &self,
        base: &PriceBook,
        at: Option<&str>,
    ) -> Result<PriceBook, StoreError> {
        let mut tx = self.pool.begin().await?;
        let book = effective_price_book_tx(&mut tx, base, at).await?;
        tx.commit().await?;
        Ok(book)
    }

    /// Generates missing cost records for usage records in the range.
    pub async fn generate_costs(
        &self,
        engine: &PricingEngine,
        from: Option<&str>,
        to: Option<&str>,
    ) -> Result<CostGeneration, StoreError> {
        let mut tx = self.pool.begin().await?;
        let generation = generate_costs_tx(&mut tx, engine, from, to, None, None).await?;
        tx.commit().await?;
        Ok(generation)
    }

    /// Explicitly recalculates costs, appending audited adjustment rows instead of
    /// rewriting the original price/markup snapshots.
    #[allow(clippy::too_many_arguments)]
    pub async fn recalculate_costs(
        &self,
        engine: &PricingEngine,
        actor: PrincipalId,
        reason: &str,
        from: Option<&str>,
        to: Option<&str>,
        tenant_id: Option<TenantId>,
    ) -> Result<CostRecalculation, StoreError> {
        validate_reason(reason)?;
        let mut tx = self.pool.begin().await?;
        let recalc_row = sqlx::query(
            "INSERT INTO cost_recalculations \
             (actor_principal_id, reason, from_at, to_at, tenant_id) \
             VALUES ($1, $2, $3::timestamptz, $4::timestamptz, $5) \
             RETURNING id",
        )
        .bind(actor.0)
        .bind(reason)
        .bind(from)
        .bind(to)
        .bind(tenant_id.map(|tenant| tenant.0))
        .fetch_one(&mut *tx)
        .await?;
        let recalc_id: i64 = recalc_row.try_get("id")?;
        let rows = load_usage_rows_tx(&mut tx, from, to, tenant_id).await?;
        let mut records_processed = 0_u64;
        let mut adjustments_written = 0_u64;
        for row in &rows {
            records_processed += 1;
            let lines = cost_lines_for_usage_tx(&mut tx, engine, row).await?;
            let existing = load_existing_cost_rows_tx(&mut tx, row.id).await?;
            if existing.is_empty() {
                adjustments_written +=
                    insert_cost_lines_tx(&mut tx, row, &lines, None, Some(recalc_id), "final")
                        .await?;
                continue;
            }
            let mut existing_by_category: std::collections::BTreeMap<
                sap_domain::cost::CostCategory,
                Vec<&ExistingCostRow>,
            > = std::collections::BTreeMap::new();
            for old in &existing {
                existing_by_category
                    .entry(old.category)
                    .or_default()
                    .push(old);
            }
            let mut new_by_category: std::collections::BTreeMap<
                sap_domain::cost::CostCategory,
                &sap_domain::cost::PricedCostLine,
            > = std::collections::BTreeMap::new();
            for line in &lines {
                new_by_category.insert(line.line.category, line);
            }
            let mut categories: Vec<sap_domain::cost::CostCategory> =
                existing_by_category.keys().copied().collect();
            for category in new_by_category.keys() {
                if !existing_by_category.contains_key(category) {
                    categories.push(*category);
                }
            }
            categories.sort();
            categories.dedup();
            let mut sequence = 0_u64;
            for category in categories {
                let old_rows = existing_by_category
                    .get(&category)
                    .cloned()
                    .unwrap_or_default();
                let old_raw: Decimal = old_rows.iter().map(|row| row.raw_cost_usd).sum();
                let old_markup: Decimal = old_rows.iter().map(|row| row.markup_usd).sum();
                let old_tenant: Decimal = old_rows.iter().map(|row| row.tenant_price_usd).sum();
                let old_quantity: Decimal = old_rows.iter().map(|row| row.quantity).sum();
                let old = old_rows.first().copied();
                if let Some(new_line) = new_by_category.get(&category) {
                    let new_raw = new_line.line.raw_cost_usd;
                    let new_markup = new_line.markup_usd;
                    let new_tenant = new_line.tenant_price_usd;
                    let old_source = old.map(|row| row.price_source);
                    let old_priced = old.map(|row| row.priced);
                    let old_unit_price = old.map(|row| row.unit_price_usd);
                    let changed = new_raw != old_raw
                        || new_markup != old_markup
                        || new_tenant != old_tenant
                        || old_source != Some(new_line.line.price_source)
                        || old_priced != Some(new_line.line.priced)
                        || old_unit_price != Some(new_line.line.unit_price_usd);
                    if !changed {
                        continue;
                    }
                    sequence += 1;
                    let line = &new_line.line;
                    let key = format!("recalc:{recalc_id}:{}:{sequence}", row.id);
                    insert_adjustment_row_tx(
                        &mut tx,
                        row,
                        AdjustmentRow {
                            key: &key,
                            corrects_id: old.map(|row| row.id),
                            reason,
                            operation: &row.operation,
                            dimension: &line.dimension,
                            category: line.category,
                            billing_class: line.billing_class,
                            admin_only: line.admin_only,
                            quantity: line.quantity - old_quantity,
                            unit: line.unit,
                            unit_price_usd: line.unit_price_usd,
                            raw_cost_usd: new_raw - old_raw,
                            markup_percent: new_line.markup_percent,
                            markup_usd: new_markup - old_markup,
                            tenant_price_usd: new_tenant - old_tenant,
                            price_source: line.price_source,
                            priced: line.priced,
                            unpriced_reason: line.unpriced_reason.as_deref(),
                            price_snapshot: &line.price_snapshot,
                            recalc_id,
                        },
                    )
                    .await?;
                    adjustments_written += 1;
                } else if let Some(old) = old {
                    sequence += 1;
                    let key = format!("recalc:{recalc_id}:{}:{sequence}", row.id);
                    insert_adjustment_row_tx(
                        &mut tx,
                        row,
                        AdjustmentRow {
                            key: &key,
                            corrects_id: Some(old.id),
                            reason,
                            operation: &old.operation,
                            dimension: &old.dimension,
                            category: old.category,
                            billing_class: old.billing_class,
                            admin_only: old.admin_only,
                            quantity: -old_quantity,
                            unit: old.unit,
                            unit_price_usd: old.unit_price_usd,
                            raw_cost_usd: -old_raw,
                            markup_percent: old.markup_percent,
                            markup_usd: -old_markup,
                            tenant_price_usd: -old_tenant,
                            price_source: old.price_source,
                            priced: old.priced,
                            unpriced_reason: old.unpriced_reason.as_deref(),
                            price_snapshot: &old.price_snapshot,
                            recalc_id,
                        },
                    )
                    .await?;
                    adjustments_written += 1;
                }
            }
        }
        sqlx::query(
            "UPDATE cost_recalculations \
             SET status = 'completed', records_processed = $2, adjustments_written = $3, \
                 completed_at = now() \
             WHERE id = $1",
        )
        .bind(recalc_id)
        .bind(i64::try_from(records_processed).unwrap_or(i64::MAX))
        .bind(i64::try_from(adjustments_written).unwrap_or(i64::MAX))
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO admin_audit \
             (actor_principal_id, action, target_type, target_id, details) \
             VALUES ($1, 'costs.recalculate', 'cost_recalculation', $2, $3)",
        )
        .bind(actor.0)
        .bind(recalc_id.to_string())
        .bind(json!({
            "reason": reason,
            "from": from,
            "to": to,
            "tenant_id": tenant_id.map(|tenant| tenant.0.to_string()),
            "records_processed": records_processed,
            "adjustments_written": adjustments_written,
        }))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(CostRecalculation {
            id: recalc_id,
            reason: reason.to_owned(),
            records_processed,
            adjustments_written,
        })
    }

    /// Reconciles attributed, overhead, and idle machine cost for one hour and
    /// writes the admin-only idle cost line(s) so everything sums to full cost.
    pub async fn reconcile_machine_hour_cost(
        &self,
        engine: &PricingEngine,
        machine_id: &str,
        hour_start: &str,
    ) -> Result<MachineCostReconciliationResult, StoreError> {
        let reconciliation = self.reconcile_machine_hour(machine_id, hour_start).await?;
        let end: String = sqlx::query_scalar(
            "SELECT to_char(($1::timestamptz + interval '1 hour') AT TIME ZONE 'UTC', \
                'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')",
        )
        .bind(hour_start)
        .fetch_one(&self.pool)
        .await?;
        self.generate_costs(engine, Some(hour_start), Some(&end))
            .await?;
        let mut tx = self.pool.begin().await?;
        let effective = effective_price_book_tx(&mut tx, &engine.book, Some(hour_start)).await?;
        let effective_engine = PricingEngine::new(effective);
        let machine = machine_context_tx(
            &mut tx,
            &effective_engine,
            machine_id,
            hour_start,
            Some(&end),
        )
        .await?;
        let quote = effective_engine.machine_quote(&machine);
        let attributed_text: String = sqlx::query_scalar(
            "SELECT COALESCE(SUM(raw_cost_usd), 0)::text FROM cost_records \
             WHERE machine = $1 AND billing_class = 'attributed' \
               AND hour_bucket >= date_trunc('hour', $2::timestamptz) \
               AND hour_bucket < date_trunc('hour', $2::timestamptz) + interval '1 hour'",
        )
        .bind(machine_id)
        .bind(hour_start)
        .fetch_one(&mut *tx)
        .await?;
        let overhead_text: String = sqlx::query_scalar(
            "SELECT COALESCE(SUM(raw_cost_usd), 0)::text FROM cost_records \
             WHERE machine = $1 AND billing_class = 'overhead' \
               AND hour_bucket >= date_trunc('hour', $2::timestamptz) \
               AND hour_bucket < date_trunc('hour', $2::timestamptz) + interval '1 hour'",
        )
        .bind(machine_id)
        .bind(hour_start)
        .fetch_one(&mut *tx)
        .await?;
        let attributed = decimal_from_text(&attributed_text, "attributed cost")?;
        let overhead = decimal_from_text(&overhead_text, "overhead cost")?;
        let uptime = usage_decimal(reconciliation.uptime_seconds)
            .map_err(|error| StoreError::Validation(error.to_string()))?;
        let result = reconcile_machine_cost(&quote, uptime, attributed, overhead)
            .map_err(|error| StoreError::Validation(error.to_string()))?;
        let mut idle_lines = 0_u64;
        {
            let parts = quote.split_amount(result.idle_cost_usd);
            for (category, amount) in parts {
                let (dimension, unit, unit_price) = match category {
                    sap_domain::cost::CostCategory::Gpu => (
                        "gpu_seconds",
                        sap_domain::cost::CostUnit::GpuHour,
                        quote.gpu_per_gpu_hour_usd,
                    ),
                    sap_domain::cost::CostCategory::Cpu => (
                        "cpu_seconds",
                        sap_domain::cost::CostUnit::VcpuHour,
                        quote.cpu_per_vcpu_hour_usd,
                    ),
                    _ => (
                        "ram_gb_seconds",
                        sap_domain::cost::CostUnit::GbHour,
                        quote.ram_per_gb_hour_usd,
                    ),
                };
                let quantity = if unit_price > Decimal::ZERO {
                    amount / unit_price
                } else {
                    Decimal::ZERO
                };
                let key = format!("idle:{machine_id}:{hour_start}:{}", category.as_str());
                let snapshot = json!({
                    "machine_id": machine_id,
                    "hour_start": hour_start,
                    "whole_hourly_usd": quote.whole_hourly_usd.to_string(),
                    "machine_quote": quote.snapshot,
                });
                let inserted = sqlx::query(
                    "INSERT INTO cost_records \
                     (idempotency_key, entry_kind, occurred_at, hour_bucket, day_bucket, \
                      tenant_id, machine, operation, dimension, category, billing_class, \
                      admin_only, quantity, unit, unit_price_usd, raw_cost_usd, \
                      markup_percent, markup_usd, tenant_price_usd, price_source, priced, \
                      price_snapshot, finality) \
                     VALUES ($1, 'cost', $2::timestamptz, \
                       date_trunc('hour', $2::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC', \
                       date_trunc('day', $2::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC', \
                       $3, $4, 'machine', $5, $6, 'idle', true, $7::numeric, $8, \
                       $9::numeric, $10::numeric, 0, 0, 0, $11, $12, $13, 'final') \
                     ON CONFLICT (idempotency_key) DO UPDATE SET \
                       quantity = EXCLUDED.quantity, unit_price_usd = EXCLUDED.unit_price_usd, \
                       raw_cost_usd = EXCLUDED.raw_cost_usd, price_source = EXCLUDED.price_source, \
                       priced = EXCLUDED.priced, price_snapshot = EXCLUDED.price_snapshot",
                )
                .bind(&key)
                .bind(hour_start)
                .bind(SHARED_OVERHEAD_TENANT_ID.0)
                .bind(machine_id)
                .bind(dimension)
                .bind(category.as_str())
                .bind(decimal_bind(quantity))
                .bind(unit.as_str())
                .bind(decimal_bind(unit_price))
                .bind(decimal_bind(amount))
                .bind(quote.source.as_str())
                .bind(!quote.unpriced)
                .bind(&snapshot)
                .execute(&mut *tx)
                .await?;
                idle_lines += inserted.rows_affected();
            }
        }
        tx.commit().await?;
        Ok(MachineCostReconciliationResult {
            machine_id: machine_id.to_owned(),
            hour_start: reconciliation.hour_start,
            price_source: quote.source,
            reconciliation: result,
            idle_lines,
        })
    }

    /// Stores an AWS instance price lookup in the durable cache.
    pub async fn cache_aws_price(
        &self,
        rate: &AwsInstanceRate,
        expires_at: &str,
        raw: &Value,
    ) -> Result<(), StoreError> {
        if rate.instance_type.trim().is_empty() || rate.region.trim().is_empty() {
            return Err(StoreError::Validation(
                "AWS cached price requires instance_type and region".into(),
            ));
        }
        if rate.on_demand_hourly < Decimal::ZERO
            || rate.spot_hourly.is_some_and(|price| price < Decimal::ZERO)
        {
            return Err(StoreError::Validation(
                "AWS cached price must not be negative".into(),
            ));
        }
        sqlx::query(
            "INSERT INTO aws_price_cache \
             (instance_type, region, vcpus, ram_gb, gpu_count, on_demand_hourly, spot_hourly, \
              compute_comparable, expires_at, raw) \
             VALUES ($1, $2, $3, $4::numeric, $5, $6::numeric, $7::numeric, $8, \
                     $9::timestamptz, $10) \
             ON CONFLICT (instance_type, region) DO UPDATE SET \
               vcpus = EXCLUDED.vcpus, ram_gb = EXCLUDED.ram_gb, \
               gpu_count = EXCLUDED.gpu_count, on_demand_hourly = EXCLUDED.on_demand_hourly, \
               spot_hourly = EXCLUDED.spot_hourly, \
               compute_comparable = EXCLUDED.compute_comparable, \
               fetched_at = now(), expires_at = EXCLUDED.expires_at, raw = EXCLUDED.raw",
        )
        .bind(rate.instance_type.trim().to_ascii_lowercase())
        .bind(rate.region.trim().to_ascii_lowercase())
        .bind(i32::try_from(rate.vcpus).unwrap_or(i32::MAX))
        .bind(decimal_bind(rate.ram_gb))
        .bind(i32::try_from(rate.gpu_count).unwrap_or(i32::MAX))
        .bind(decimal_bind(rate.on_demand_hourly))
        .bind(rate.spot_hourly.map(decimal_bind))
        .bind(&rate.compute_comparable)
        .bind(expires_at)
        .bind(raw)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Loads cached AWS prices, optionally allowing stale entries for outage fallback.
    pub async fn cached_aws_prices(
        &self,
        at: Option<&str>,
        allow_stale: bool,
    ) -> Result<Vec<AwsInstanceRate>, StoreError> {
        let rows = sqlx::query(
            "SELECT instance_type, region, vcpus, ram_gb::text AS ram_gb, gpu_count, \
                    on_demand_hourly::text AS on_demand_hourly, \
                    spot_hourly::text AS spot_hourly, compute_comparable \
             FROM aws_price_cache \
             WHERE $2 OR expires_at > COALESCE($1::timestamptz, now()) \
             ORDER BY region, instance_type",
        )
        .bind(at)
        .bind(allow_stale)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(cached_rate_from_row).collect()
    }

    /// Deletes one cached AWS price entry.
    pub async fn delete_aws_price_cache(
        &self,
        instance_type: &str,
        region: &str,
    ) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM aws_price_cache WHERE instance_type = $1 AND region = $2")
            .bind(instance_type.trim().to_ascii_lowercase())
            .bind(region.trim().to_ascii_lowercase())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Loads one cached AWS price (fresh, or stale when allowed) as a pricing input.
    pub async fn cached_aws_rate(
        &self,
        instance_type: &str,
        region: &str,
        at: Option<&str>,
        allow_stale: bool,
    ) -> Result<Option<AwsInstanceRate>, StoreError> {
        let row = sqlx::query(
            "SELECT instance_type, region, vcpus, ram_gb::text AS ram_gb, gpu_count, \
                    on_demand_hourly::text AS on_demand_hourly, \
                    spot_hourly::text AS spot_hourly, compute_comparable \
             FROM aws_price_cache \
             WHERE instance_type = $1 AND region = $2 \
               AND ($4 OR expires_at > COALESCE($3::timestamptz, now()))",
        )
        .bind(instance_type.trim().to_ascii_lowercase())
        .bind(region.trim().to_ascii_lowercase())
        .bind(at)
        .bind(allow_stale)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(cached_rate_from_row).transpose()
    }
}

fn cached_rate_from_row(row: &sqlx::postgres::PgRow) -> Result<AwsInstanceRate, StoreError> {
    Ok(AwsInstanceRate {
        instance_type: row.try_get("instance_type")?,
        region: row.try_get("region")?,
        vcpus: u32::try_from(row.try_get::<i32, _>("vcpus")?).unwrap_or(0),
        ram_gb: decimal_from_text(&row.try_get::<String, _>("ram_gb")?, "ram_gb")?,
        gpu_count: u32::try_from(row.try_get::<i32, _>("gpu_count")?).unwrap_or(0),
        on_demand_hourly: decimal_from_text(
            &row.try_get::<String, _>("on_demand_hourly")?,
            "on_demand_hourly",
        )?,
        spot_hourly: row
            .try_get::<Option<String>, _>("spot_hourly")?
            .map(|value| decimal_from_text(&value, "spot_hourly"))
            .transpose()?,
        compute_comparable: row.try_get("compute_comparable")?,
        origin: AwsRateOrigin::Cached,
    })
}

fn validate_reason(reason: &str) -> Result<(), StoreError> {
    let length = reason.trim().chars().count();
    if length == 0 || length > 1000 {
        return Err(StoreError::Validation(
            "cost reason must contain 1 to 1000 characters".into(),
        ));
    }
    Ok(())
}

fn validate_price_unit(scope_kind: &str, unit: &str) -> Result<(), StoreError> {
    let known = match scope_kind {
        "machine" | "group" => MACHINE_UNITS.contains(&unit),
        "storage" => STORAGE_UNITS.contains(&unit),
        "request" => REQUEST_UNITS.contains(&unit),
        "network" => NETWORK_UNITS.contains(&unit),
        "email" => unit == "usd_per_message",
        "external_service" => EXTERNAL_UNITS.contains(&unit),
        "operation" => sap_domain::USAGE_DIMENSIONS.contains(&unit),
        _ => false,
    };
    if !known {
        return Err(StoreError::Validation(format!(
            "unknown cost price unit '{unit}' for scope kind '{scope_kind}'"
        )));
    }
    Ok(())
}

async fn effective_price_book_tx(
    tx: &mut Transaction<'_, Postgres>,
    base: &PriceBook,
    at: Option<&str>,
) -> Result<PriceBook, StoreError> {
    let rows = sqlx::query(
        "SELECT DISTINCT ON (scope_kind, scope_key, unit) \
                scope_kind, scope_key, unit, price_usd::text AS price_usd \
         FROM cost_price_overrides \
         WHERE effective_from <= COALESCE($1::timestamptz, now()) \
         ORDER BY scope_kind, scope_key, unit, effective_from DESC, id DESC",
    )
    .bind(at)
    .fetch_all(&mut **tx)
    .await?;
    let mut book = base.clone();
    let mut db_machines: Vec<sap_domain::cost::MachinePriceOverride> = Vec::new();
    for row in rows {
        let scope_kind: String = row.try_get("scope_kind")?;
        let scope_key: String = row.try_get("scope_key")?;
        let unit: String = row.try_get("unit")?;
        let price = decimal_from_text(&row.try_get::<String, _>("price_usd")?, "price_usd")?;
        match scope_kind.as_str() {
            "machine" | "group" => {
                let pattern = if scope_kind == "group" && !scope_key.starts_with("group:") {
                    format!("group:{scope_key}")
                } else {
                    scope_key
                };
                let entry = db_machines
                    .iter_mut()
                    .find(|machine| machine.match_pattern == pattern);
                let machine = if let Some(entry) = entry {
                    entry
                } else {
                    db_machines.push(sap_domain::cost::MachinePriceOverride {
                        match_pattern: pattern,
                        ..sap_domain::cost::MachinePriceOverride::default()
                    });
                    db_machines.last_mut().expect("inserted machine override")
                };
                match unit.as_str() {
                    "usd_per_vcpu_hour" => machine.usd_per_vcpu_hour = Some(price),
                    "usd_per_gb_hour" => machine.usd_per_gb_hour = Some(price),
                    "usd_per_gpu_hour" => machine.usd_per_gpu_hour = Some(price),
                    "whole_usd_per_hour" => machine.whole_usd_per_hour = Some(price),
                    "usd_per_compute_hour" => machine.usd_per_compute_hour = Some(price),
                    "gpu_share" => machine.gpu_share = Some(price),
                    _ => {}
                }
            }
            "storage" => {
                let entry = book.storage.entry(scope_key).or_default();
                match unit.as_str() {
                    "usd_per_gb_month" => entry.usd_per_gb_month = Some(price),
                    "usd_per_request_write" => entry.usd_per_request_write = Some(price),
                    "usd_per_request_read" => entry.usd_per_request_read = Some(price),
                    "usd_per_request_list" => entry.usd_per_request_list = Some(price),
                    _ => {}
                }
            }
            "request" => match unit.as_str() {
                "usd_per_write" => book.requests.usd_per_write = Some(price),
                "usd_per_read" => book.requests.usd_per_read = Some(price),
                "usd_per_list" => book.requests.usd_per_list = Some(price),
                _ => {}
            },
            "network" => match unit.as_str() {
                "usd_per_gb_internet_in" => book.network.usd_per_gb_internet_in = Some(price),
                "usd_per_gb_internet_out" => book.network.usd_per_gb_internet_out = Some(price),
                "usd_per_gb_same_region_in" => {
                    book.network.usd_per_gb_same_region_in = Some(price);
                }
                "usd_per_gb_same_region_out" => {
                    book.network.usd_per_gb_same_region_out = Some(price);
                }
                "usd_per_gb_other_region_in" => {
                    book.network.usd_per_gb_other_region_in = Some(price);
                }
                "usd_per_gb_other_region_out" => {
                    book.network.usd_per_gb_other_region_out = Some(price);
                }
                _ => {}
            },
            "email" => {
                if unit == "usd_per_message" {
                    book.email.usd_per_message = Some(price);
                }
            }
            "external_service" => {
                let entry = book.external_services.entry(scope_key).or_default();
                match unit.as_str() {
                    "usd_per_unit" => entry.usd_per_unit = Some(price),
                    "usd_per_token" => entry.usd_per_token = Some(price),
                    _ => {}
                }
            }
            "operation" => {
                book.operation_prices
                    .entry(scope_key)
                    .or_default()
                    .insert(unit, price);
            }
            _ => {}
        }
    }
    // Machine-specific DB overrides precede group overrides, which precede config.
    db_machines.sort_by_key(|machine| {
        if machine.match_pattern.starts_with("group:") {
            1
        } else {
            0
        }
    });
    db_machines.append(&mut book.machines);
    book.machines = db_machines;
    Ok(book)
}

async fn load_usage_rows_tx(
    tx: &mut Transaction<'_, Postgres>,
    from: Option<&str>,
    to: Option<&str>,
    tenant_id: Option<TenantId>,
) -> Result<Vec<UsageRow>, StoreError> {
    let rows = sqlx::query(
        "SELECT id, \
                to_char(occurred_at AT TIME ZONE 'UTC', \
                  'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS occurred_at, \
                tenant_id, app_id, app_user_id, recording_id, resource_kind, resource_id, \
                operation, dimension, amount, quality, billable, overhead_cause, machine, \
                stage, destination, network_class, request_type, direction, model \
         FROM usage_records \
         WHERE ($1::timestamptz IS NULL OR occurred_at >= $1::timestamptz) \
           AND ($2::timestamptz IS NULL OR occurred_at < $2::timestamptz) \
           AND ($3::uuid IS NULL OR tenant_id = $3) \
         ORDER BY id",
    )
    .bind(from)
    .bind(to)
    .bind(tenant_id.map(|tenant| tenant.0))
    .fetch_all(&mut **tx)
    .await?;
    rows.iter().map(UsageRow::from_row).collect()
}

async fn cost_lines_for_usage_tx(
    tx: &mut Transaction<'_, Postgres>,
    base_engine: &PricingEngine,
    row: &UsageRow,
) -> Result<Vec<sap_domain::cost::PricedCostLine>, StoreError> {
    let book = effective_price_book_tx(tx, &base_engine.book, Some(&row.occurred_at)).await?;
    let engine = PricingEngine::new(book);
    let markup = tenant_markup_tx(tx, TenantId(row.tenant_id), Some(&row.occurred_at)).await?;
    let machine = if let Some(machine_id) = row.machine.as_deref() {
        Some(machine_context_tx(tx, &engine, machine_id, &row.occurred_at, None).await?)
    } else {
        None
    };
    let billing = if row.billable {
        CostBillingClass::Attributed
    } else {
        row.overhead_cause
            .as_deref()
            .and_then(|cause| CostBillingClass::parse("overhead", Some(cause)))
            .unwrap_or(CostBillingClass::Overhead(
                sap_domain::OverheadCause::SharedService,
            ))
    };
    let cloud = machine
        .as_ref()
        .map(|machine| sap_domain::cost::CloudContext {
            provider: machine.provider,
            region: machine.region.clone(),
        });
    let input = CostUsageInput {
        operation: row.operation.clone(),
        dimension: row.dimension.clone(),
        amount: usage_decimal(row.amount)
            .map_err(|error| StoreError::InvalidData(format!("usage amount: {error}")))?,
        billing,
        machine,
        cloud,
        destination: row.destination.clone(),
        network_class: row
            .network_class
            .as_deref()
            .and_then(sap_domain::NetworkClass::parse),
        request_type: row
            .request_type
            .as_deref()
            .and_then(sap_domain::ObjectRequestKind::parse),
        direction: row.direction.as_deref().and_then(|value| match value {
            "in" => Some(sap_domain::NetworkDirection::In),
            "out" => Some(sap_domain::NetworkDirection::Out),
            _ => None,
        }),
        model: row.model.clone(),
        stage: row.stage.clone(),
        tenant_markup_percent: markup,
    };
    engine
        .cost_usage(&input)
        .map_err(|error| StoreError::InvalidData(format!("cost calculation: {error}")))
}

async fn tenant_markup_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: TenantId,
    at: Option<&str>,
) -> Result<Decimal, StoreError> {
    let text: Option<String> = sqlx::query_scalar(
        "SELECT markup_percent::text FROM cost_markups \
         WHERE tenant_id = $1 AND effective_from <= COALESCE($2::timestamptz, now()) \
         ORDER BY effective_from DESC, id DESC LIMIT 1",
    )
    .bind(tenant_id.0)
    .bind(at)
    .fetch_optional(&mut **tx)
    .await?;
    text.as_deref()
        .map(|value| decimal_from_text(value, "markup_percent"))
        .transpose()
        .map(|value| value.unwrap_or(Decimal::ZERO))
}

async fn machine_context_tx(
    tx: &mut Transaction<'_, Postgres>,
    engine: &PricingEngine,
    machine_id: &str,
    at: &str,
    before: Option<&str>,
) -> Result<MachineContext, StoreError> {
    let row = sqlx::query(
        "SELECT instance_type, hardware FROM machine_heartbeats \
         WHERE machine_id = $1 AND observed_at <= $2::timestamptz \
           AND ($3::timestamptz IS NULL OR observed_at < $3::timestamptz) \
         ORDER BY observed_at DESC, id DESC LIMIT 1",
    )
    .bind(machine_id)
    .bind(at)
    .bind(before)
    .fetch_optional(&mut **tx)
    .await?;
    let (instance_type, hardware) = match row {
        Some(row) => (
            row.try_get::<String, _>("instance_type")?,
            row.try_get::<Value, _>("hardware")?,
        ),
        None => ("unknown".to_owned(), json!({})),
    };
    Ok(MachineContext::from_heartbeat(
        machine_id,
        &instance_type,
        &hardware,
        &engine.book.aws,
    ))
}

async fn generate_costs_tx(
    tx: &mut Transaction<'_, Postgres>,
    engine: &PricingEngine,
    from: Option<&str>,
    to: Option<&str>,
    tenant_id: Option<TenantId>,
    recalc_id: Option<i64>,
) -> Result<CostGeneration, StoreError> {
    let rows = load_usage_rows_tx(tx, from, to, tenant_id).await?;
    let mut generation = CostGeneration::default();
    for row in &rows {
        generation.usage_records += 1;
        let existing: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM cost_records \
             WHERE usage_record_id = $1 AND entry_kind = 'cost'",
        )
        .bind(row.id)
        .fetch_one(&mut **tx)
        .await?;
        if existing > 0 {
            continue;
        }
        let lines = cost_lines_for_usage_tx(tx, engine, row).await?;
        let finality = if row.quality == "estimated" || lines.iter().any(|line| !line.line.priced) {
            "provisional"
        } else {
            "final"
        };
        generation.cost_records +=
            insert_cost_lines_tx(tx, row, &lines, None, recalc_id, finality).await?;
    }
    Ok(generation)
}

async fn insert_cost_lines_tx(
    tx: &mut Transaction<'_, Postgres>,
    row: &UsageRow,
    lines: &[sap_domain::cost::PricedCostLine],
    corrects_id: Option<i64>,
    recalc_id: Option<i64>,
    finality: &str,
) -> Result<u64, StoreError> {
    let mut inserted = 0_u64;
    for (index, priced) in lines.iter().enumerate() {
        let line = &priced.line;
        let key = format!("usage:{}:{index}", row.id);
        inserted += insert_cost_record_tx(
            tx,
            CostRecordInsert {
                key: &key,
                entry_kind: "cost",
                corrects_id,
                adjustment_reason: None,
                row,
                operation: &row.operation,
                dimension: &line.dimension,
                category: line.category,
                billing_class: line.billing_class,
                admin_only: line.admin_only,
                quantity: line.quantity,
                unit: line.unit,
                unit_price_usd: line.unit_price_usd,
                raw_cost_usd: line.raw_cost_usd,
                markup_percent: priced.markup_percent,
                markup_usd: priced.markup_usd,
                tenant_price_usd: priced.tenant_price_usd,
                price_source: line.price_source,
                priced: line.priced,
                unpriced_reason: line.unpriced_reason.as_deref(),
                price_snapshot: &line.price_snapshot,
                finality,
                recalculation_id: recalc_id,
            },
        )
        .await?;
    }
    Ok(inserted)
}

struct CostRecordInsert<'a> {
    key: &'a str,
    entry_kind: &'a str,
    corrects_id: Option<i64>,
    adjustment_reason: Option<&'a str>,
    row: &'a UsageRow,
    operation: &'a str,
    dimension: &'a str,
    category: sap_domain::cost::CostCategory,
    billing_class: CostBillingClass,
    admin_only: bool,
    quantity: Decimal,
    unit: sap_domain::cost::CostUnit,
    unit_price_usd: Decimal,
    raw_cost_usd: Decimal,
    markup_percent: Decimal,
    markup_usd: Decimal,
    tenant_price_usd: Decimal,
    price_source: PriceSource,
    priced: bool,
    unpriced_reason: Option<&'a str>,
    price_snapshot: &'a Value,
    finality: &'a str,
    recalculation_id: Option<i64>,
}

async fn insert_cost_record_tx(
    tx: &mut Transaction<'_, Postgres>,
    record: CostRecordInsert<'_>,
) -> Result<u64, StoreError> {
    let result = sqlx::query(
        "INSERT INTO cost_records \
         (idempotency_key, entry_kind, corrects_id, adjustment_reason, usage_record_id, \
          occurred_at, hour_bucket, day_bucket, tenant_id, app_id, app_user_id, \
          recording_id, resource_kind, resource_id, machine, stage, model, destination, \
          network_class, request_type, direction, operation, dimension, category, \
          billing_class, overhead_cause, admin_only, quantity, unit, unit_price_usd, \
          raw_cost_usd, markup_percent, markup_usd, tenant_price_usd, price_source, priced, \
          unpriced_reason, price_snapshot, finality, recalculation_id, estimated) \
         VALUES ($1, $2, $3, $4, $5, $6::timestamptz, \
           date_trunc('hour', $6::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC', \
           date_trunc('day', $6::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC', \
           $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, \
           $23, $24, $25, $26::numeric, $27, $28::numeric, $29::numeric, $30::numeric, \
           $31::numeric, $32::numeric, $33, $34, $35, $36, $37, $38, $39) \
         ON CONFLICT (idempotency_key) DO NOTHING",
    )
    .bind(record.key)
    .bind(record.entry_kind)
    .bind(record.corrects_id)
    .bind(record.adjustment_reason)
    .bind(record.row.id)
    .bind(&record.row.occurred_at)
    .bind(record.row.tenant_id)
    .bind(record.row.app_id)
    .bind(record.row.app_user_id)
    .bind(record.row.recording_id)
    .bind(&record.row.resource_kind)
    .bind(record.row.resource_id)
    .bind(&record.row.machine)
    .bind(&record.row.stage)
    .bind(&record.row.model)
    .bind(&record.row.destination)
    .bind(&record.row.network_class)
    .bind(&record.row.request_type)
    .bind(&record.row.direction)
    .bind(record.operation)
    .bind(record.dimension)
    .bind(record.category.as_str())
    .bind(record.billing_class.as_str())
    .bind(
        record
            .billing_class
            .overhead_cause()
            .map(|cause| cause.as_str()),
    )
    .bind(record.admin_only)
    .bind(decimal_bind(record.quantity))
    .bind(record.unit.as_str())
    .bind(decimal_bind(record.unit_price_usd))
    .bind(decimal_bind(record.raw_cost_usd))
    .bind(decimal_bind(record.markup_percent))
    .bind(decimal_bind(record.markup_usd))
    .bind(decimal_bind(record.tenant_price_usd))
    .bind(record.price_source.as_str())
    .bind(record.priced)
    .bind(record.unpriced_reason)
    .bind(record.price_snapshot)
    .bind(record.finality)
    .bind(record.recalculation_id)
    .bind(record.row.quality == "estimated")
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected())
}

struct AdjustmentRow<'a> {
    key: &'a str,
    corrects_id: Option<i64>,
    reason: &'a str,
    operation: &'a str,
    dimension: &'a str,
    category: sap_domain::cost::CostCategory,
    billing_class: CostBillingClass,
    admin_only: bool,
    quantity: Decimal,
    unit: sap_domain::cost::CostUnit,
    unit_price_usd: Decimal,
    raw_cost_usd: Decimal,
    markup_percent: Decimal,
    markup_usd: Decimal,
    tenant_price_usd: Decimal,
    price_source: PriceSource,
    priced: bool,
    unpriced_reason: Option<&'a str>,
    price_snapshot: &'a Value,
    recalc_id: i64,
}

async fn insert_adjustment_row_tx(
    tx: &mut Transaction<'_, Postgres>,
    row: &UsageRow,
    adjustment: AdjustmentRow<'_>,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO cost_records \
         (idempotency_key, entry_kind, corrects_id, adjustment_reason, usage_record_id, \
          occurred_at, hour_bucket, day_bucket, tenant_id, app_id, app_user_id, \
          recording_id, resource_kind, resource_id, machine, stage, model, destination, \
          network_class, request_type, direction, operation, dimension, category, \
          billing_class, overhead_cause, admin_only, quantity, unit, unit_price_usd, \
          raw_cost_usd, markup_percent, markup_usd, tenant_price_usd, price_source, priced, \
          unpriced_reason, price_snapshot, finality, recalculation_id, estimated) \
         VALUES ($1, 'adjustment', $2, $3, $4, $5::timestamptz, \
           date_trunc('hour', $5::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC', \
           date_trunc('day', $5::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC', \
           $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, \
           $22, $23, $24, $25::numeric, $26, $27::numeric, $28::numeric, $29::numeric, \
           $30::numeric, $31::numeric, $32, $33, $34, $35, 'adjusted', $36, $37) \
         ON CONFLICT (idempotency_key) DO NOTHING",
    )
    .bind(adjustment.key)
    .bind(adjustment.corrects_id)
    .bind(adjustment.reason)
    .bind(row.id)
    .bind(&row.occurred_at)
    .bind(row.tenant_id)
    .bind(row.app_id)
    .bind(row.app_user_id)
    .bind(row.recording_id)
    .bind(&row.resource_kind)
    .bind(row.resource_id)
    .bind(&row.machine)
    .bind(&row.stage)
    .bind(&row.model)
    .bind(&row.destination)
    .bind(&row.network_class)
    .bind(&row.request_type)
    .bind(&row.direction)
    .bind(adjustment.operation)
    .bind(adjustment.dimension)
    .bind(adjustment.category.as_str())
    .bind(adjustment.billing_class.as_str())
    .bind(
        adjustment
            .billing_class
            .overhead_cause()
            .map(|cause| cause.as_str()),
    )
    .bind(adjustment.admin_only)
    .bind(decimal_bind(adjustment.quantity))
    .bind(adjustment.unit.as_str())
    .bind(decimal_bind(adjustment.unit_price_usd))
    .bind(decimal_bind(adjustment.raw_cost_usd))
    .bind(decimal_bind(adjustment.markup_percent))
    .bind(decimal_bind(adjustment.markup_usd))
    .bind(decimal_bind(adjustment.tenant_price_usd))
    .bind(adjustment.price_source.as_str())
    .bind(adjustment.priced)
    .bind(adjustment.unpriced_reason)
    .bind(adjustment.price_snapshot)
    .bind(adjustment.recalc_id)
    .bind(row.quality == "estimated")
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn load_existing_cost_rows_tx(
    tx: &mut Transaction<'_, Postgres>,
    usage_record_id: i64,
) -> Result<Vec<ExistingCostRow>, StoreError> {
    let rows = sqlx::query(
        "SELECT id, operation, dimension, category, billing_class, overhead_cause, \
                admin_only, quantity::text AS quantity, unit, unit_price_usd::text AS unit_price_usd, \
                raw_cost_usd::text AS raw_cost_usd, markup_percent::text AS markup_percent, \
                markup_usd::text AS markup_usd, tenant_price_usd::text AS tenant_price_usd, \
                price_source, priced, unpriced_reason, price_snapshot \
         FROM cost_records \
         WHERE usage_record_id = $1 AND entry_kind IN ('cost', 'adjustment') \
         ORDER BY id",
    )
    .bind(usage_record_id)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|row| {
            let category: String = row.try_get("category")?;
            let billing_class: String = row.try_get("billing_class")?;
            let overhead_cause: Option<String> = row.try_get("overhead_cause")?;
            let unit: String = row.try_get("unit")?;
            let price_source: String = row.try_get("price_source")?;
            Ok(ExistingCostRow {
                id: row.try_get("id")?,
                operation: row.try_get("operation")?,
                dimension: row.try_get("dimension")?,
                category: sap_domain::cost::CostCategory::parse(&category).ok_or_else(|| {
                    StoreError::InvalidData(format!("invalid cost category '{category}'"))
                })?,
                billing_class: CostBillingClass::parse(&billing_class, overhead_cause.as_deref())
                    .ok_or_else(|| {
                    StoreError::InvalidData(format!("invalid cost billing class '{billing_class}'"))
                })?,
                admin_only: row.try_get("admin_only")?,
                quantity: decimal_from_text(&row.try_get::<String, _>("quantity")?, "quantity")?,
                unit: cost_unit_from_str(&unit)?,
                unit_price_usd: decimal_from_text(
                    &row.try_get::<String, _>("unit_price_usd")?,
                    "unit_price_usd",
                )?,
                raw_cost_usd: decimal_from_text(
                    &row.try_get::<String, _>("raw_cost_usd")?,
                    "raw_cost_usd",
                )?,
                markup_percent: decimal_from_text(
                    &row.try_get::<String, _>("markup_percent")?,
                    "markup_percent",
                )?,
                markup_usd: decimal_from_text(
                    &row.try_get::<String, _>("markup_usd")?,
                    "markup_usd",
                )?,
                tenant_price_usd: decimal_from_text(
                    &row.try_get::<String, _>("tenant_price_usd")?,
                    "tenant_price_usd",
                )?,
                price_source: PriceSource::parse(&price_source).ok_or_else(|| {
                    StoreError::InvalidData(format!("invalid price source '{price_source}'"))
                })?,
                priced: row.try_get("priced")?,
                unpriced_reason: row.try_get("unpriced_reason")?,
                price_snapshot: row.try_get("price_snapshot")?,
            })
        })
        .collect()
}

fn cost_unit_from_str(value: &str) -> Result<sap_domain::cost::CostUnit, StoreError> {
    use sap_domain::cost::CostUnit;
    match value {
        "gpu_hour" => Ok(CostUnit::GpuHour),
        "vcpu_hour" => Ok(CostUnit::VcpuHour),
        "gb_hour" => Ok(CostUnit::GbHour),
        "gb_month" => Ok(CostUnit::GbMonth),
        "request" => Ok(CostUnit::Request),
        "gb" => Ok(CostUnit::Gb),
        "message" => Ok(CostUnit::Message),
        "unit" => Ok(CostUnit::Unit),
        "token" => Ok(CostUnit::Token),
        "second" => Ok(CostUnit::Second),
        "item" => Ok(CostUnit::Item),
        other => Err(StoreError::InvalidData(format!(
            "invalid cost unit '{other}'"
        ))),
    }
}
