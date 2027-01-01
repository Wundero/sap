//! Tenant budget alert settings, per-period alert history, and evaluation.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use sap_domain::TenantId;
use serde_json::json;
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use crate::spend::{
    TenantSpendRecord, TenantSpendStatus, decimal_bind, format_ts, lock_spend_record_tx,
    spend_totals_tx, status_from_record_tx,
};
use crate::{Store, StoreError};

/// One tenant alert amount with its effective active state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantBudgetAlertAmount {
    /// Alert threshold in tenant price USD, including markup.
    pub amount_usd: Decimal,
    /// Whether the threshold is at or below the current effective limit.
    pub active: bool,
}

/// Tenant budget alert settings, active state, and current spend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantBudgetAlertsStatus {
    /// Underlying spend limit, period, current spend, and reserved spend.
    pub status: TenantSpendStatus,
    /// Configured alert amounts in ascending order.
    pub alerts: Vec<TenantBudgetAlertAmount>,
}

/// One persisted budget alert history entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetAlertEventRecord {
    /// Event identifier.
    pub id: Uuid,
    /// Evaluation batch shared by coalesced alerts.
    pub batch_id: Uuid,
    /// Tenant identifier.
    pub tenant_id: TenantId,
    /// Period start for the alert.
    pub period_start: String,
    /// `threshold` or `limit_reached`.
    pub kind: String,
    /// Threshold amount for `threshold` alerts.
    pub threshold_usd: Option<Decimal>,
    /// Current spend when the alert fired.
    pub current_spend_usd: Decimal,
    /// Effective limit at the time, when any.
    pub limit_usd: Option<Decimal>,
    /// Trigger timestamp.
    pub triggered_at: String,
}

/// Newly fired alerts from one evaluation batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetAlertTransition {
    /// Tenant identifier.
    pub tenant_id: TenantId,
    /// Evaluation batch identifier.
    pub batch_id: Uuid,
    /// Current period start.
    pub period_start: DateTime<Utc>,
    /// Current period next reset.
    pub next_reset_at: DateTime<Utc>,
    /// Current spend when the alerts fired.
    pub current_spend_usd: Decimal,
    /// Effective limit at the time, when any.
    pub effective_limit_usd: Option<Decimal>,
    /// Newly crossed threshold amounts in ascending order.
    pub fired_thresholds_usd: Vec<Decimal>,
    /// Whether the distinct limit-reached alert fired.
    pub limit_reached: bool,
    /// Tenant webhook event identifier.
    pub webhook_event_id: Uuid,
}

/// Validates, sorts, and deduplicates alert amounts.
pub(crate) fn normalize_alert_amounts(amounts: &[Decimal]) -> Result<Vec<Decimal>, StoreError> {
    let mut normalized = Vec::with_capacity(amounts.len());
    for amount in amounts {
        if *amount <= Decimal::ZERO {
            return Err(StoreError::Validation(
                "budget alert amount must be greater than zero".into(),
            ));
        }
        normalized.push(amount.normalize());
    }
    normalized.sort();
    normalized.dedup();
    Ok(normalized)
}

pub(crate) async fn default_alerts_in_tx(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<Vec<Decimal>, StoreError> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT amount_usd::text FROM tenant_spend_default_alerts ORDER BY amount_usd",
    )
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|text| {
            sap_domain::cost::parse_decimal(text)
                .map_err(|error| StoreError::InvalidData(error.to_string()))
        })
        .collect()
}

pub(crate) async fn replace_default_alerts_tx(
    tx: &mut Transaction<'_, Postgres>,
    amounts: &[Decimal],
) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM tenant_spend_default_alerts")
        .execute(&mut **tx)
        .await?;
    for amount in amounts {
        sqlx::query("INSERT INTO tenant_spend_default_alerts (amount_usd) VALUES ($1::numeric)")
            .bind(decimal_bind(*amount))
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

pub(crate) async fn initialize_tenant_alerts_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: TenantId,
) -> Result<(), StoreError> {
    let amounts = default_alerts_in_tx(tx).await?;
    for amount in amounts {
        sqlx::query(
            "INSERT INTO tenant_spend_alerts (tenant_id, amount_usd) \
             VALUES ($1, $2::numeric) ON CONFLICT (tenant_id, amount_usd) DO NOTHING",
        )
        .bind(tenant_id.0)
        .bind(decimal_bind(amount))
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

pub(crate) async fn replace_tenant_alerts_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: TenantId,
    amounts: &[Decimal],
) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM tenant_spend_alerts WHERE tenant_id = $1")
        .bind(tenant_id.0)
        .execute(&mut **tx)
        .await?;
    for amount in amounts {
        sqlx::query(
            "INSERT INTO tenant_spend_alerts (tenant_id, amount_usd) VALUES ($1, $2::numeric)",
        )
        .bind(tenant_id.0)
        .bind(decimal_bind(*amount))
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

async fn tenant_alerts_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: TenantId,
) -> Result<Vec<Decimal>, StoreError> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT amount_usd::text FROM tenant_spend_alerts \
         WHERE tenant_id = $1 ORDER BY amount_usd",
    )
    .bind(tenant_id.0)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|text| {
            sap_domain::cost::parse_decimal(text)
                .map_err(|error| StoreError::InvalidData(error.to_string()))
        })
        .collect()
}

fn with_active_state(
    amounts: Vec<Decimal>,
    effective_limit_usd: Option<Decimal>,
) -> Vec<TenantBudgetAlertAmount> {
    amounts
        .into_iter()
        .map(|amount_usd| TenantBudgetAlertAmount {
            amount_usd,
            active: effective_limit_usd.is_none_or(|limit| amount_usd <= limit),
        })
        .collect()
}

async fn alerts_status_tx(
    tx: &mut Transaction<'_, Postgres>,
    record: TenantSpendRecord,
    now: DateTime<Utc>,
) -> Result<TenantBudgetAlertsStatus, StoreError> {
    let amounts = tenant_alerts_tx(tx, record.tenant_id).await?;
    let status = status_from_record_tx(tx, record, now).await?;
    let alerts = with_active_state(amounts, status.effective_limit_usd);
    Ok(TenantBudgetAlertsStatus { status, alerts })
}

/// Emits a tenant `spend.alerts.updated` webhook event in the current transaction.
pub(crate) async fn emit_alerts_updated_event_tx(
    tx: &mut Transaction<'_, Postgres>,
    status: &TenantBudgetAlertsStatus,
) -> Result<(), StoreError> {
    let record = &status.status.record;
    let alerts: Vec<serde_json::Value> = status
        .alerts
        .iter()
        .map(|alert| {
            json!({
                "amount_usd": decimal_bind(alert.amount_usd),
                "active": alert.active,
            })
        })
        .collect();
    crate::webhooks::emit_tenant_webhook_event_tx(
        tx,
        record.tenant_id,
        "spend.alerts.updated",
        json!({
            "tenant_id": record.tenant_id.0,
            "effective_limit_usd": status.status.effective_limit_usd.map(decimal_bind),
            "current_spend_usd": decimal_bind(status.status.current_spend_usd),
            "next_reset_at": format_ts(record.next_reset_at),
            "alerts": alerts,
        }),
    )
    .await?;
    Ok(())
}

pub(crate) async fn emit_alerts_updated_from_status_tx(
    tx: &mut Transaction<'_, Postgres>,
    status: &TenantSpendStatus,
) -> Result<(), StoreError> {
    let amounts = tenant_alerts_tx(tx, status.record.tenant_id).await?;
    let alerts = with_active_state(amounts, status.effective_limit_usd);
    let alerts: Vec<serde_json::Value> = alerts
        .iter()
        .map(|alert| {
            json!({
                "amount_usd": decimal_bind(alert.amount_usd),
                "active": alert.active,
            })
        })
        .collect();
    crate::webhooks::emit_tenant_webhook_event_tx(
        tx,
        status.record.tenant_id,
        "spend.alerts.updated",
        json!({
            "tenant_id": status.record.tenant_id.0,
            "effective_limit_usd": status.effective_limit_usd.map(decimal_bind),
            "current_spend_usd": decimal_bind(status.current_spend_usd),
            "next_reset_at": format_ts(status.record.next_reset_at),
            "alerts": alerts,
        }),
    )
    .await?;
    Ok(())
}

fn row_to_event(row: &sqlx::postgres::PgRow) -> Result<BudgetAlertEventRecord, StoreError> {
    let threshold_text: Option<String> = row.try_get("threshold_usd")?;
    let spend_text: String = row.try_get("current_spend_usd")?;
    let limit_text: Option<String> = row.try_get("limit_usd")?;
    Ok(BudgetAlertEventRecord {
        id: row.try_get("id")?,
        batch_id: row.try_get("batch_id")?,
        tenant_id: TenantId(row.try_get("tenant_id")?),
        period_start: row.try_get("period_start")?,
        kind: row.try_get("kind")?,
        threshold_usd: threshold_text
            .as_deref()
            .map(sap_domain::cost::parse_decimal)
            .transpose()
            .map_err(|error| StoreError::InvalidData(error.to_string()))?,
        current_spend_usd: sap_domain::cost::parse_decimal(&spend_text)
            .map_err(|error| StoreError::InvalidData(error.to_string()))?,
        limit_usd: limit_text
            .as_deref()
            .map(sap_domain::cost::parse_decimal)
            .transpose()
            .map_err(|error| StoreError::InvalidData(error.to_string()))?,
        triggered_at: row.try_get("triggered_at")?,
    })
}

impl Store {
    /// Returns alert settings, active state, and current spend for a tenant.
    pub async fn tenant_budget_alerts_status(
        &self,
        tenant_id: TenantId,
    ) -> Result<TenantBudgetAlertsStatus, StoreError> {
        let now = Utc::now();
        let mut tx = self.pool.begin().await?;
        let record = lock_spend_record_tx(&mut tx, tenant_id, now).await?;
        let status = alerts_status_tx(&mut tx, record, now).await?;
        tx.commit().await?;
        Ok(status)
    }

    /// Replaces a tenant's alert amounts and emits a webhook event.
    ///
    /// New amounts above the effective limit are rejected; existing inactive
    /// amounts may remain in the submitted list.
    pub async fn set_tenant_budget_alerts(
        &self,
        tenant_id: TenantId,
        amounts: &[Decimal],
    ) -> Result<TenantBudgetAlertsStatus, StoreError> {
        let normalized = normalize_alert_amounts(amounts)?;
        let now = Utc::now();
        let mut tx = self.pool.begin().await?;
        let record = lock_spend_record_tx(&mut tx, tenant_id, now).await?;
        let existing = tenant_alerts_tx(&mut tx, tenant_id).await?;
        if let Some(limit) = record.effective_limit_usd()
            && let Some(invalid) = normalized
                .iter()
                .find(|amount| **amount > limit && !existing.contains(amount))
        {
            return Err(StoreError::Validation(format!(
                "budget alert amount {invalid} exceeds the effective spend limit {limit}"
            )));
        }
        replace_tenant_alerts_tx(&mut tx, tenant_id, &normalized).await?;
        let status = alerts_status_tx(&mut tx, record, now).await?;
        emit_alerts_updated_event_tx(&mut tx, &status).await?;
        tx.commit().await?;
        Ok(status)
    }

    /// Returns recent alert history for a tenant, newest first.
    pub async fn budget_alert_history(
        &self,
        tenant_id: TenantId,
        limit: i64,
    ) -> Result<Vec<BudgetAlertEventRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, batch_id, tenant_id, \
                    to_char(period_start AT TIME ZONE 'UTC', \
                      'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS period_start, \
                    kind, threshold_usd::text AS threshold_usd, \
                    current_spend_usd::text AS current_spend_usd, \
                    limit_usd::text AS limit_usd, \
                    to_char(triggered_at AT TIME ZONE 'UTC', \
                      'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS triggered_at \
             FROM tenant_budget_alert_events \
             WHERE tenant_id = $1 \
             ORDER BY triggered_at DESC, id DESC LIMIT $2",
        )
        .bind(tenant_id.0)
        .bind(limit.clamp(1, 500))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(row_to_event).collect()
    }

    /// Lists tenant IDs that have a spend-limit row to evaluate for alerts.
    pub async fn budget_alert_tenant_ids(&self) -> Result<Vec<TenantId>, StoreError> {
        let ids: Vec<Uuid> =
            sqlx::query_scalar("SELECT tenant_id FROM tenant_spend_limits ORDER BY tenant_id")
                .fetch_all(&self.pool)
                .await?;
        Ok(ids.into_iter().map(TenantId).collect())
    }

    /// Evaluates active alerts and the limit-reached alert in an existing transaction.
    ///
    /// History uniqueness plus the tenant spend row lock make each alert fire at
    /// most once per tenant period across replicas and retries.
    pub async fn evaluate_budget_alerts_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        tenant_id: TenantId,
        now: DateTime<Utc>,
    ) -> Result<Option<BudgetAlertTransition>, StoreError> {
        let record = lock_spend_record_tx(tx, tenant_id, now).await?;
        let (spend, _) = spend_totals_tx(tx, &record, now).await?;
        let effective_limit_usd = record.effective_limit_usd();
        let amounts = tenant_alerts_tx(tx, tenant_id).await?;
        let fired: HashSet<String> = sqlx::query_scalar(
            "SELECT alert_key FROM tenant_budget_alert_events \
             WHERE tenant_id = $1 AND period_start = $2::timestamptz",
        )
        .bind(tenant_id.0)
        .bind(format_ts(record.period_start))
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .collect();
        let mut fired_thresholds_usd: Vec<Decimal> = amounts
            .into_iter()
            .filter(|amount| effective_limit_usd.is_none_or(|limit| *amount <= limit))
            .filter(|amount| *amount <= spend)
            .filter(|amount| !fired.contains(&format!("threshold:{}", decimal_bind(*amount))))
            .collect();
        fired_thresholds_usd.sort();
        fired_thresholds_usd.dedup();
        let limit_reached = effective_limit_usd.is_some_and(|limit| spend >= limit)
            && !fired.contains("limit_reached");
        if fired_thresholds_usd.is_empty() && !limit_reached {
            return Ok(None);
        }
        let batch_id = Uuid::now_v7();
        let period_start_text = format_ts(record.period_start);
        let period_start_sql = period_start_text.clone();
        let limit_text = effective_limit_usd.map(decimal_bind);
        for amount in &fired_thresholds_usd {
            let key = format!("threshold:{}", decimal_bind(*amount));
            sqlx::query(
                "INSERT INTO tenant_budget_alert_events \
                 (id, tenant_id, batch_id, period_start, alert_key, kind, threshold_usd, \
                  current_spend_usd, limit_usd, triggered_at) \
                 VALUES ($1, $2, $3, $4::timestamptz, $5, 'threshold', $6::numeric, \
                         $7::numeric, $8::numeric, $9::timestamptz)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant_id.0)
            .bind(batch_id)
            .bind(&period_start_sql)
            .bind(&key)
            .bind(decimal_bind(*amount))
            .bind(decimal_bind(spend))
            .bind(limit_text.as_deref())
            .bind(format_ts(now))
            .execute(&mut **tx)
            .await?;
        }
        if limit_reached {
            sqlx::query(
                "INSERT INTO tenant_budget_alert_events \
                 (id, tenant_id, batch_id, period_start, alert_key, kind, threshold_usd, \
                  current_spend_usd, limit_usd, triggered_at) \
                 VALUES ($1, $2, $3, $4::timestamptz, 'limit_reached', 'limit_reached', NULL, \
                         $5::numeric, $6::numeric, $7::timestamptz)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant_id.0)
            .bind(batch_id)
            .bind(&period_start_sql)
            .bind(decimal_bind(spend))
            .bind(limit_text.as_deref())
            .bind(format_ts(now))
            .execute(&mut **tx)
            .await?;
        }
        let thresholds_json: Vec<String> = fired_thresholds_usd
            .iter()
            .map(|amount| decimal_bind(*amount))
            .collect();
        let webhook_event_id = crate::webhooks::emit_tenant_webhook_event_tx(
            tx,
            tenant_id,
            "spend.alert.triggered",
            json!({
                "tenant_id": tenant_id.0,
                "batch_id": batch_id,
                "period_start": period_start_text,
                "next_reset_at": format_ts(record.next_reset_at),
                "current_spend_usd": decimal_bind(spend),
                "effective_limit_usd": limit_text,
                "thresholds_usd": thresholds_json,
                "limit_reached": limit_reached,
            }),
        )
        .await?;
        Ok(Some(BudgetAlertTransition {
            tenant_id,
            batch_id,
            period_start: record.period_start,
            next_reset_at: record.next_reset_at,
            current_spend_usd: spend,
            effective_limit_usd,
            fired_thresholds_usd,
            limit_reached,
            webhook_event_id,
        }))
    }
}
