//! Per-tenant spend limits, reset schedules, defaults, and cost reservations.

use chrono::{DateTime, Datelike, NaiveDate, SecondsFormat, Utc};
use rust_decimal::Decimal;
use sap_domain::TenantId;
use sap_domain::spend::{
    ResetPeriodError, ResetSchedule, ResetUnit, advance_period, next_period_start,
    period_containing, utc_midnight,
};
use serde_json::json;
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use crate::{Store, StoreError};

/// A scheduled reset-period change applying at a future reset boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSpendPeriod {
    /// Reset unit.
    pub unit: ResetUnit,
    /// Number of units per period.
    pub length: u32,
    /// Original monthly anchor day.
    pub anchor_day: u8,
    /// Boundary at which this schedule starts.
    pub effective_at: DateTime<Utc>,
}

/// Stored spend-limit and reset schedule state for one tenant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantSpendRecord {
    /// Tenant identifier.
    pub tenant_id: TenantId,
    /// Admin maximum in USD; `None` means unlimited.
    pub admin_limit_usd: Option<Decimal>,
    /// Tenant self-limit in USD; `None` means unlimited.
    pub tenant_limit_usd: Option<Decimal>,
    /// Current reset unit.
    pub period_unit: ResetUnit,
    /// Current reset length.
    pub period_length: u32,
    /// Current monthly anchor day.
    pub period_anchor_day: u8,
    /// Current period start (00:00 UTC).
    pub period_start: DateTime<Utc>,
    /// Next reset boundary (00:00 UTC).
    pub next_reset_at: DateTime<Utc>,
    /// Pending scheduled reset-period change.
    pub pending: Option<PendingSpendPeriod>,
    /// Last update timestamp.
    pub updated_at: String,
}

impl TenantSpendRecord {
    /// Lower of the admin maximum and tenant self-limit; `None` is unlimited.
    #[must_use]
    pub fn effective_limit_usd(&self) -> Option<Decimal> {
        match (self.admin_limit_usd, self.tenant_limit_usd) {
            (Some(admin), Some(tenant)) => Some(admin.min(tenant)),
            (Some(admin), None) => Some(admin),
            (None, Some(tenant)) => Some(tenant),
            (None, None) => None,
        }
    }
}

/// Current spend and effective limit for a tenant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantSpendStatus {
    /// Stored limits and reset schedule.
    pub record: TenantSpendRecord,
    /// Effective limit; `None` is unlimited.
    pub effective_limit_usd: Option<Decimal>,
    /// Actual attributed tenant price in the current period.
    pub current_spend_usd: Decimal,
    /// Expected tenant price currently reserved by active quota reservations.
    pub reserved_spend_usd: Decimal,
}

/// Deployment-wide defaults snapshot for new tenants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantSpendDefaults {
    /// Default admin maximum; `None` is unlimited.
    pub admin_limit_usd: Option<Decimal>,
    /// Default tenant self-limit; `None` is unlimited.
    pub tenant_limit_usd: Option<Decimal>,
    /// Default reset unit.
    pub period_unit: ResetUnit,
    /// Default reset length.
    pub period_length: u32,
    /// Reference start date used to derive new tenants' current period.
    pub period_start_date: NaiveDate,
    /// Default alert amounts in tenant price USD.
    pub alert_amounts_usd: Vec<Decimal>,
    /// Last update timestamp.
    pub updated_at: String,
}

/// Request to replace deployment spend defaults.
#[derive(Debug, Clone)]
pub struct SpendDefaultsInput {
    /// Admin maximum; `None` is unlimited.
    pub admin_limit_usd: Option<Decimal>,
    /// Tenant self-limit; `None` is unlimited.
    pub tenant_limit_usd: Option<Decimal>,
    /// Default reset unit.
    pub period_unit: ResetUnit,
    /// Default reset length.
    pub period_length: u32,
    /// Reference start date.
    pub period_start_date: NaiveDate,
    /// Alert amounts; `None` keeps the current deployment alert defaults.
    pub alert_amounts_usd: Option<Vec<Decimal>>,
    /// Apply the new defaults to all existing tenants.
    pub apply_to_existing: bool,
}

fn parse_ts(text: &str) -> Result<DateTime<Utc>, StoreError> {
    DateTime::parse_from_rfc3339(text)
        .map(|value| value.with_timezone(&Utc))
        .map_err(|error| StoreError::InvalidData(format!("invalid timestamp '{text}': {error}")))
}

pub(crate) fn format_ts(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn period_error(error: ResetPeriodError) -> StoreError {
    StoreError::Validation(error.to_string())
}

fn row_to_record(row: &sqlx::postgres::PgRow) -> Result<TenantSpendRecord, StoreError> {
    let admin_text: Option<String> = row.try_get("admin_limit_usd")?;
    let tenant_text: Option<String> = row.try_get("tenant_limit_usd")?;
    let unit_text: String = row.try_get("period_unit")?;
    let pending_unit: Option<String> = row.try_get("pending_period_unit")?;
    let pending_length: Option<i32> = row.try_get("pending_period_length")?;
    let pending_day: Option<i16> = row.try_get("pending_period_anchor_day")?;
    let pending_effective: Option<String> = row.try_get("pending_effective_at")?;
    let pending = match (pending_unit, pending_length, pending_day, pending_effective) {
        (Some(unit), Some(length), Some(day), Some(effective)) => Some(PendingSpendPeriod {
            unit: ResetUnit::parse(&unit)
                .ok_or_else(|| StoreError::InvalidData(format!("invalid reset unit '{unit}'")))?,
            length: u32::try_from(length)
                .map_err(|_| StoreError::InvalidData("invalid period length".into()))?,
            anchor_day: u8::try_from(day)
                .map_err(|_| StoreError::InvalidData("invalid anchor day".into()))?,
            effective_at: parse_ts(&effective)?,
        }),
        _ => None,
    };
    Ok(TenantSpendRecord {
        tenant_id: TenantId(row.try_get("tenant_id")?),
        admin_limit_usd: admin_text
            .as_deref()
            .map(sap_domain::cost::parse_decimal)
            .transpose()
            .map_err(|error| StoreError::InvalidData(error.to_string()))?,
        tenant_limit_usd: tenant_text
            .as_deref()
            .map(sap_domain::cost::parse_decimal)
            .transpose()
            .map_err(|error| StoreError::InvalidData(error.to_string()))?,
        period_unit: ResetUnit::parse(&unit_text)
            .ok_or_else(|| StoreError::InvalidData(format!("invalid reset unit '{unit_text}'")))?,
        period_length: u32::try_from(row.try_get::<i32, _>("period_length")?)
            .map_err(|_| StoreError::InvalidData("invalid period length".into()))?,
        period_anchor_day: u8::try_from(row.try_get::<i16, _>("period_anchor_day")?)
            .map_err(|_| StoreError::InvalidData("invalid anchor day".into()))?,
        period_start: parse_ts(&row.try_get::<String, _>("period_start")?)?,
        next_reset_at: parse_ts(&row.try_get::<String, _>("next_reset_at")?)?,
        pending,
        updated_at: row.try_get("updated_at")?,
    })
}

pub(crate) fn decimal_bind(value: Decimal) -> String {
    value.normalize().to_string()
}

fn validate_limit(limit: Option<Decimal>, field: &str) -> Result<(), StoreError> {
    if let Some(limit) = limit
        && limit < Decimal::ZERO
    {
        return Err(StoreError::Validation(format!(
            "{field} must not be negative"
        )));
    }
    Ok(())
}

pub(crate) async fn defaults_in_tx(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<TenantSpendDefaults, StoreError> {
    let row = sqlx::query(
        "SELECT admin_limit_usd::text AS admin_limit_usd, tenant_limit_usd::text AS tenant_limit_usd, \
                period_unit, period_length, \
                to_char(period_start_date, 'YYYY-MM-DD') AS period_start_date, \
                to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS updated_at \
         FROM tenant_spend_defaults WHERE id = true",
    )
    .fetch_one(&mut **tx)
    .await?;
    let admin_text: Option<String> = row.try_get("admin_limit_usd")?;
    let tenant_text: Option<String> = row.try_get("tenant_limit_usd")?;
    let unit_text: String = row.try_get("period_unit")?;
    let start_text: String = row.try_get("period_start_date")?;
    Ok(TenantSpendDefaults {
        admin_limit_usd: admin_text
            .as_deref()
            .map(sap_domain::cost::parse_decimal)
            .transpose()
            .map_err(|error| StoreError::InvalidData(error.to_string()))?,
        tenant_limit_usd: tenant_text
            .as_deref()
            .map(sap_domain::cost::parse_decimal)
            .transpose()
            .map_err(|error| StoreError::InvalidData(error.to_string()))?,
        period_unit: ResetUnit::parse(&unit_text)
            .ok_or_else(|| StoreError::InvalidData(format!("invalid reset unit '{unit_text}'")))?,
        period_length: u32::try_from(row.try_get::<i32, _>("period_length")?)
            .map_err(|_| StoreError::InvalidData("invalid default period length".into()))?,
        period_start_date: NaiveDate::parse_from_str(&start_text, "%Y-%m-%d").map_err(|error| {
            StoreError::InvalidData(format!("invalid default period start date: {error}"))
        })?,
        alert_amounts_usd: crate::budget_alerts::default_alerts_in_tx(tx).await?,
        updated_at: row.try_get("updated_at")?,
    })
}

/// Inserts a tenant spend row from current deployment defaults.
pub(crate) async fn initialize_tenant_spend_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: TenantId,
    now: DateTime<Utc>,
) -> Result<(), StoreError> {
    let defaults = defaults_in_tx(tx).await?;
    let schedule = ResetSchedule::from_start_date(
        defaults.period_unit,
        defaults.period_length,
        defaults.period_start_date,
    )
    .map_err(period_error)?;
    let (period_start, next_reset) =
        period_containing(defaults.period_start_date, schedule, now).map_err(period_error)?;
    let inserted = sqlx::query(
        "INSERT INTO tenant_spend_limits \
         (tenant_id, admin_limit_usd, tenant_limit_usd, period_unit, period_length, \
          period_anchor_day, period_start, next_reset_at) \
         VALUES ($1, $2::numeric, $3::numeric, $4, $5, $6, $7::timestamptz, $8::timestamptz) \
         ON CONFLICT (tenant_id) DO NOTHING",
    )
    .bind(tenant_id.0)
    .bind(defaults.admin_limit_usd.map(decimal_bind))
    .bind(defaults.tenant_limit_usd.map(decimal_bind))
    .bind(defaults.period_unit.as_str())
    .bind(i32::try_from(defaults.period_length).unwrap_or(i32::MAX))
    .bind(i16::from(schedule.anchor_day))
    .bind(format_ts(period_start))
    .bind(format_ts(next_reset))
    .execute(&mut **tx)
    .await?;
    if inserted.rows_affected() == 1 {
        crate::budget_alerts::initialize_tenant_alerts_tx(tx, tenant_id).await?;
    }
    Ok(())
}

pub(crate) async fn lock_spend_record_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: TenantId,
    now: DateTime<Utc>,
) -> Result<TenantSpendRecord, StoreError> {
    let row = sqlx::query("SELECT tenant_id, admin_limit_usd::text AS admin_limit_usd, tenant_limit_usd::text AS tenant_limit_usd, period_unit, period_length, period_anchor_day, to_char(period_start AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS period_start, to_char(next_reset_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS next_reset_at, pending_period_unit, pending_period_length, pending_period_anchor_day, to_char(pending_effective_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS pending_effective_at, to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS updated_at FROM tenant_spend_limits WHERE tenant_id = $1 FOR UPDATE")
        .bind(tenant_id.0)
        .fetch_optional(&mut **tx)
        .await?;
    let row = match row {
        Some(row) => row,
        None => {
            let exists: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM tenants WHERE id = $1)")
                    .bind(tenant_id.0)
                    .fetch_one(&mut **tx)
                    .await?;
            if !exists {
                return Err(StoreError::NotFound("tenant not found".into()));
            }
            initialize_tenant_spend_tx(tx, tenant_id, now).await?;
            sqlx::query("SELECT tenant_id, admin_limit_usd::text AS admin_limit_usd, tenant_limit_usd::text AS tenant_limit_usd, period_unit, period_length, period_anchor_day, to_char(period_start AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS period_start, to_char(next_reset_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS next_reset_at, pending_period_unit, pending_period_length, pending_period_anchor_day, to_char(pending_effective_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS pending_effective_at, to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS updated_at FROM tenant_spend_limits WHERE tenant_id = $1 FOR UPDATE")
                .bind(tenant_id.0)
                .fetch_one(&mut **tx)
                .await?
        }
    };
    let mut record = row_to_record(&row)?;
    let changed = refresh_record_tx(tx, &mut record, now).await?;
    if changed {
        let row = sqlx::query("SELECT tenant_id, admin_limit_usd::text AS admin_limit_usd, tenant_limit_usd::text AS tenant_limit_usd, period_unit, period_length, period_anchor_day, to_char(period_start AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS period_start, to_char(next_reset_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS next_reset_at, pending_period_unit, pending_period_length, pending_period_anchor_day, to_char(pending_effective_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS pending_effective_at, to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS updated_at FROM tenant_spend_limits WHERE tenant_id = $1")
            .bind(tenant_id.0)
            .fetch_one(&mut **tx)
            .await?;
        record = row_to_record(&row)?;
    }
    Ok(record)
}

async fn refresh_record_tx(
    tx: &mut Transaction<'_, Postgres>,
    record: &mut TenantSpendRecord,
    now: DateTime<Utc>,
) -> Result<bool, StoreError> {
    let mut changed = false;
    let mut schedule = ResetSchedule::new(
        record.period_unit,
        record.period_length,
        record.period_anchor_day,
    )
    .map_err(period_error)?;
    let mut period_start = record.period_start;
    let mut next_reset = record.next_reset_at;
    if let Some(pending) = record.pending.clone()
        && pending.effective_at <= now
    {
        schedule = ResetSchedule::new(pending.unit, pending.length, pending.anchor_day)
            .map_err(period_error)?;
        period_start = pending.effective_at;
        next_reset = next_period_start(period_start, schedule).map_err(period_error)?;
        record.period_unit = pending.unit;
        record.period_length = pending.length;
        record.period_anchor_day = pending.anchor_day;
        record.pending = None;
        changed = true;
    }
    let (advanced_start, advanced_next) =
        advance_period(period_start, next_reset, schedule, now).map_err(period_error)?;
    if advanced_start != period_start || advanced_next != next_reset {
        changed = true;
    }
    if changed {
        record.period_start = advanced_start;
        record.next_reset_at = advanced_next;
        sqlx::query(
            "UPDATE tenant_spend_limits SET \
                 period_unit = $2, period_length = $3, period_anchor_day = $4, \
                 period_start = $5::timestamptz, next_reset_at = $6::timestamptz, \
                 pending_period_unit = $7, pending_period_length = $8, \
                 pending_period_anchor_day = $9, pending_effective_at = $10::timestamptz, \
                 updated_at = now() \
             WHERE tenant_id = $1",
        )
        .bind(record.tenant_id.0)
        .bind(record.period_unit.as_str())
        .bind(i32::try_from(record.period_length).unwrap_or(i32::MAX))
        .bind(i16::from(record.period_anchor_day))
        .bind(format_ts(record.period_start))
        .bind(format_ts(record.next_reset_at))
        .bind(record.pending.as_ref().map(|p| p.unit.as_str()))
        .bind(
            record
                .pending
                .as_ref()
                .map(|p| i32::try_from(p.length).unwrap_or(i32::MAX)),
        )
        .bind(record.pending.as_ref().map(|p| i16::from(p.anchor_day)))
        .bind(record.pending.as_ref().map(|p| format_ts(p.effective_at)))
        .execute(&mut **tx)
        .await?;
    }
    Ok(changed)
}

pub(crate) async fn spend_totals_tx(
    tx: &mut Transaction<'_, Postgres>,
    record: &TenantSpendRecord,
    now: DateTime<Utc>,
) -> Result<(Decimal, Decimal), StoreError> {
    let spend_text: String = sqlx::query_scalar(
        "SELECT COALESCE(SUM(tenant_price_usd), 0)::text FROM cost_records \
         WHERE tenant_id = $1 \
           AND occurred_at >= $2::timestamptz AND occurred_at < $3::timestamptz \
           AND billing_class = 'attributed' AND admin_only = false",
    )
    .bind(record.tenant_id.0)
    .bind(format_ts(record.period_start))
    .bind(format_ts(record.next_reset_at))
    .fetch_one(&mut **tx)
    .await?;
    let reserved_text: String = sqlx::query_scalar(
        "SELECT COALESCE(SUM(cost_reserved_usd), 0)::text FROM quota_reservations \
         WHERE tenant_id = $1 AND state = 'reserved' AND expires_at > $2::timestamptz \
           AND cost_period_start = $3::timestamptz AND cost_reserved_usd IS NOT NULL",
    )
    .bind(record.tenant_id.0)
    .bind(format_ts(now))
    .bind(format_ts(record.period_start))
    .fetch_one(&mut **tx)
    .await?;
    let spend = sap_domain::cost::parse_decimal(&spend_text)
        .map_err(|error| StoreError::InvalidData(error.to_string()))?;
    let reserved = sap_domain::cost::parse_decimal(&reserved_text)
        .map_err(|error| StoreError::InvalidData(error.to_string()))?;
    Ok((spend, reserved))
}

pub(crate) async fn status_from_record_tx(
    tx: &mut Transaction<'_, Postgres>,
    record: TenantSpendRecord,
    now: DateTime<Utc>,
) -> Result<TenantSpendStatus, StoreError> {
    let (current_spend_usd, reserved_spend_usd) = spend_totals_tx(tx, &record, now).await?;
    let effective_limit_usd = record.effective_limit_usd();
    Ok(TenantSpendStatus {
        record,
        effective_limit_usd,
        current_spend_usd,
        reserved_spend_usd,
    })
}

impl Store {
    /// Returns the deployment defaults snapshot for new tenants.
    pub async fn spend_defaults(&self) -> Result<TenantSpendDefaults, StoreError> {
        let mut tx = self.pool.begin().await?;
        let defaults = defaults_in_tx(&mut tx).await?;
        tx.commit().await?;
        Ok(defaults)
    }

    /// Replaces deployment spend defaults and optionally applies them to existing tenants.
    pub async fn set_spend_defaults(
        &self,
        input: &SpendDefaultsInput,
        now: DateTime<Utc>,
    ) -> Result<TenantSpendDefaults, StoreError> {
        validate_limit(input.admin_limit_usd, "admin spend default")?;
        validate_limit(input.tenant_limit_usd, "tenant spend default")?;
        if let (Some(admin), Some(tenant)) = (input.admin_limit_usd, input.tenant_limit_usd)
            && tenant > admin
        {
            return Err(StoreError::Validation(
                "tenant spend default cannot exceed admin spend default".into(),
            ));
        }
        let normalized_alerts = input
            .alert_amounts_usd
            .as_deref()
            .map(crate::budget_alerts::normalize_alert_amounts)
            .transpose()?;
        let schedule = ResetSchedule::from_start_date(
            input.period_unit,
            input.period_length,
            input.period_start_date,
        )
        .map_err(period_error)?;
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE tenant_spend_defaults SET \
                 admin_limit_usd = $1::numeric, tenant_limit_usd = $2::numeric, \
                 period_unit = $3, period_length = $4, period_start_date = $5::date, \
                 updated_at = now() \
             WHERE id = true",
        )
        .bind(input.admin_limit_usd.map(decimal_bind))
        .bind(input.tenant_limit_usd.map(decimal_bind))
        .bind(input.period_unit.as_str())
        .bind(i32::try_from(input.period_length).unwrap_or(i32::MAX))
        .bind(input.period_start_date.format("%Y-%m-%d").to_string())
        .execute(&mut *tx)
        .await?;
        if let Some(alerts) = &normalized_alerts {
            crate::budget_alerts::replace_default_alerts_tx(&mut tx, alerts).await?;
        }
        if input.apply_to_existing {
            let tenant_ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM tenants ORDER BY id")
                .fetch_all(&mut *tx)
                .await?;
            for tenant in tenant_ids {
                let record = lock_spend_record_tx(&mut tx, TenantId(tenant), now).await?;
                sqlx::query(
                    "UPDATE tenant_spend_limits SET \
                         admin_limit_usd = $2::numeric, tenant_limit_usd = $3::numeric, \
                         pending_period_unit = $4, pending_period_length = $5, \
                         pending_period_anchor_day = $6, pending_effective_at = $7::timestamptz, \
                         updated_at = now() \
                     WHERE tenant_id = $1",
                )
                .bind(tenant)
                .bind(input.admin_limit_usd.map(decimal_bind))
                .bind(input.tenant_limit_usd.map(decimal_bind))
                .bind(input.period_unit.as_str())
                .bind(i32::try_from(input.period_length).unwrap_or(i32::MAX))
                .bind(i16::from(schedule.anchor_day))
                .bind(format_ts(record.next_reset_at))
                .execute(&mut *tx)
                .await?;
                if let Some(alerts) = &normalized_alerts {
                    crate::budget_alerts::replace_tenant_alerts_tx(
                        &mut tx,
                        TenantId(tenant),
                        alerts,
                    )
                    .await?;
                    let refreshed = lock_spend_record_tx(&mut tx, TenantId(tenant), now).await?;
                    let status = status_from_record_tx(&mut tx, refreshed, now).await?;
                    crate::budget_alerts::emit_alerts_updated_from_status_tx(&mut tx, &status)
                        .await?;
                }
            }
        }
        let defaults = defaults_in_tx(&mut tx).await?;
        tx.commit().await?;
        Ok(defaults)
    }

    /// Returns current limit, period, spend, and reserved spend for a tenant.
    pub async fn tenant_spend_status(
        &self,
        tenant_id: TenantId,
    ) -> Result<TenantSpendStatus, StoreError> {
        let now = Utc::now();
        let mut tx = self.pool.begin().await?;
        let record = lock_spend_record_tx(&mut tx, tenant_id, now).await?;
        let status = status_from_record_tx(&mut tx, record, now).await?;
        tx.commit().await?;
        Ok(status)
    }

    /// Sets or removes the admin maximum for a tenant and emits a webhook event.
    pub async fn set_admin_spend_limit(
        &self,
        tenant_id: TenantId,
        limit: Option<Decimal>,
    ) -> Result<TenantSpendStatus, StoreError> {
        validate_limit(limit, "admin spend limit")?;
        let now = Utc::now();
        let mut tx = self.pool.begin().await?;
        let _ = lock_spend_record_tx(&mut tx, tenant_id, now).await?;
        sqlx::query(
            "UPDATE tenant_spend_limits SET admin_limit_usd = $2::numeric, updated_at = now() \
             WHERE tenant_id = $1",
        )
        .bind(tenant_id.0)
        .bind(limit.map(decimal_bind))
        .execute(&mut *tx)
        .await?;
        let record = lock_spend_record_tx(&mut tx, tenant_id, now).await?;
        let status = status_from_record_tx(&mut tx, record, now).await?;
        emit_limit_event_tx(&mut tx, &status).await?;
        tx.commit().await?;
        Ok(status)
    }

    /// Sets or removes a tenant's self-limit; it may not exceed the admin maximum.
    pub async fn set_tenant_spend_limit(
        &self,
        tenant_id: TenantId,
        limit: Option<Decimal>,
    ) -> Result<TenantSpendStatus, StoreError> {
        validate_limit(limit, "tenant spend limit")?;
        let now = Utc::now();
        let mut tx = self.pool.begin().await?;
        let record = lock_spend_record_tx(&mut tx, tenant_id, now).await?;
        if let (Some(admin), Some(tenant)) = (record.admin_limit_usd, limit)
            && tenant > admin
        {
            return Err(StoreError::Validation(
                "tenant spend limit cannot exceed admin maximum".into(),
            ));
        }
        sqlx::query(
            "UPDATE tenant_spend_limits SET tenant_limit_usd = $2::numeric, updated_at = now() \
             WHERE tenant_id = $1",
        )
        .bind(tenant_id.0)
        .bind(limit.map(decimal_bind))
        .execute(&mut *tx)
        .await?;
        let record = lock_spend_record_tx(&mut tx, tenant_id, now).await?;
        let status = status_from_record_tx(&mut tx, record, now).await?;
        emit_limit_event_tx(&mut tx, &status).await?;
        tx.commit().await?;
        Ok(status)
    }

    /// Changes a tenant's reset period, either scheduled at next reset or starting now.
    #[allow(clippy::too_many_arguments)]
    pub async fn set_spend_reset_period(
        &self,
        tenant_id: TenantId,
        unit: ResetUnit,
        length: u32,
        start_date: Option<NaiveDate>,
        start_new_period_now: bool,
    ) -> Result<TenantSpendStatus, StoreError> {
        let now = Utc::now();
        let mut tx = self.pool.begin().await?;
        let record = lock_spend_record_tx(&mut tx, tenant_id, now).await?;
        let anchor_day = start_date
            .map(|date| u8::try_from(date.day()).unwrap_or(1))
            .unwrap_or(record.period_anchor_day);
        let schedule = ResetSchedule::new(unit, length, anchor_day).map_err(period_error)?;
        let (period_start, next_reset, pending) = if start_new_period_now {
            let period_start = utc_midnight(now.date_naive()).map_err(period_error)?;
            let next = next_period_start(period_start, schedule).map_err(period_error)?;
            (period_start, next, None)
        } else {
            (
                record.period_start,
                record.next_reset_at,
                Some(PendingSpendPeriod {
                    unit,
                    length,
                    anchor_day,
                    effective_at: record.next_reset_at,
                }),
            )
        };
        let (unit, period_length, anchor_day) = if start_new_period_now {
            (unit, length, anchor_day)
        } else {
            (
                record.period_unit,
                record.period_length,
                record.period_anchor_day,
            )
        };
        sqlx::query(
            "UPDATE tenant_spend_limits SET \
                 period_unit = $2, period_length = $3, period_anchor_day = $4, \
                 period_start = $5::timestamptz, next_reset_at = $6::timestamptz, \
                 pending_period_unit = $7, pending_period_length = $8, \
                 pending_period_anchor_day = $9, pending_effective_at = $10::timestamptz, \
                 updated_at = now() \
             WHERE tenant_id = $1",
        )
        .bind(tenant_id.0)
        .bind(unit.as_str())
        .bind(i32::try_from(period_length).unwrap_or(i32::MAX))
        .bind(i16::from(anchor_day))
        .bind(format_ts(period_start))
        .bind(format_ts(next_reset))
        .bind(pending.as_ref().map(|p| p.unit.as_str()))
        .bind(
            pending
                .as_ref()
                .map(|p| i32::try_from(p.length).unwrap_or(i32::MAX)),
        )
        .bind(pending.as_ref().map(|p| i16::from(p.anchor_day)))
        .bind(pending.as_ref().map(|p| format_ts(p.effective_at)))
        .execute(&mut *tx)
        .await?;
        let record = lock_spend_record_tx(&mut tx, tenant_id, now).await?;
        let status = status_from_record_tx(&mut tx, record, now).await?;
        let (event_unit, event_length, event_anchor, event_effective_at) = match &pending {
            Some(p) => (
                p.unit,
                p.length,
                p.anchor_day,
                Some(format_ts(p.effective_at)),
            ),
            None => (unit, period_length, anchor_day, None),
        };
        let data = json!({
            "tenant_id": tenant_id.0,
            "period_unit": event_unit.as_str(),
            "period_length": event_length,
            "period_anchor_day": event_anchor,
            "period_start": format_ts(period_start),
            "next_reset_at": format_ts(next_reset),
            "pending_effective_at": event_effective_at,
            "start_new_period_now": start_new_period_now,
        });
        crate::webhooks::emit_tenant_webhook_event_tx(
            &mut tx,
            tenant_id,
            "spend.period.updated",
            data,
        )
        .await?;
        tx.commit().await?;
        Ok(status)
    }

    /// Returns the reset time when the tenant's actual spend has reached its limit.
    pub async fn spend_limit_reached(
        &self,
        tenant_id: TenantId,
    ) -> Result<Option<String>, StoreError> {
        let now = Utc::now();
        let mut tx = self.pool.begin().await?;
        let record = lock_spend_record_tx(&mut tx, tenant_id, now).await?;
        let (spend, _) = spend_totals_tx(&mut tx, &record, now).await?;
        let reached = record
            .effective_limit_usd()
            .is_some_and(|limit| spend >= limit);
        let reset = reached.then(|| format_ts(record.next_reset_at));
        tx.commit().await?;
        Ok(reset)
    }

    /// Reserves expected tenant price on an existing quota reservation, refusing
    /// new work when the effective limit would be exceeded.
    pub(crate) async fn reserve_spend_in_tx(
        tx: &mut Transaction<'_, Postgres>,
        tenant_id: TenantId,
        reservation_id: Uuid,
        expected_tenant_price_usd: Decimal,
        enforce_limit: bool,
    ) -> Result<(), StoreError> {
        if expected_tenant_price_usd < Decimal::ZERO {
            return Err(StoreError::Validation(
                "expected spend must not be negative".into(),
            ));
        }
        let now = Utc::now();
        let record = lock_spend_record_tx(tx, tenant_id, now).await?;
        let (spend, reserved) = spend_totals_tx(tx, &record, now).await?;
        if enforce_limit
            && let Some(limit) = record.effective_limit_usd()
            && (spend >= limit || spend + reserved + expected_tenant_price_usd > limit)
        {
            return Err(StoreError::SpendLimitExceeded {
                reset_at: format_ts(record.next_reset_at),
            });
        }
        sqlx::query(
            "UPDATE quota_reservations SET cost_reserved_usd = $2::numeric, \
                    cost_period_start = $3::timestamptz \
             WHERE id = $1",
        )
        .bind(reservation_id)
        .bind(decimal_bind(expected_tenant_price_usd))
        .bind(format_ts(record.period_start))
        .execute(&mut **tx)
        .await?;
        Ok(())
    }
}

async fn emit_limit_event_tx(
    tx: &mut Transaction<'_, Postgres>,
    status: &TenantSpendStatus,
) -> Result<(), StoreError> {
    let record = &status.record;
    let data = json!({
        "tenant_id": record.tenant_id.0,
        "admin_limit_usd": record.admin_limit_usd.map(decimal_bind),
        "tenant_limit_usd": record.tenant_limit_usd.map(decimal_bind),
        "effective_limit_usd": status.effective_limit_usd.map(decimal_bind),
        "next_reset_at": format_ts(record.next_reset_at),
    });
    crate::webhooks::emit_tenant_webhook_event_tx(
        tx,
        record.tenant_id,
        "spend.limit.updated",
        data,
    )
    .await?;
    crate::budget_alerts::emit_alerts_updated_from_status_tx(tx, status).await?;
    Ok(())
}
