//! Durable quota reservations, usage ledger, and database rate limits.

use rust_decimal::Decimal;
use sap_domain::{ResourceOwner, TenantId};
use sqlx::Row;
use uuid::Uuid;

use crate::{Store, StoreError};

/// A dimension amount requested before work starts.
#[derive(Debug, Clone)]
pub struct QuotaRequest {
    /// Dimension name.
    pub dimension: String,
    /// Units to reserve.
    pub amount: i64,
}

/// Result of consuming one rate-limit unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateLimitDecision {
    /// Request may proceed.
    Allowed,
    /// Request must wait until the next fixed window.
    Limited,
}

impl Store {
    /// Creates or replaces a quota/rate policy and returns its stable id.
    pub async fn upsert_quota_policy(
        &self,
        tenant_id: TenantId,
        scope_kind: &str,
        scope_id: &str,
        dimension: &str,
        limit_value: i64,
    ) -> Result<Uuid, StoreError> {
        if !matches!(scope_kind, "tenant" | "app" | "user") || limit_value < -1 {
            return Err(StoreError::Validation("invalid quota policy".into()));
        }
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO quota_policies \
             (tenant_id, scope_kind, scope_id, dimension, limit_value) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (tenant_id, scope_kind, scope_id, dimension) \
             DO UPDATE SET limit_value = EXCLUDED.limit_value \
             RETURNING id",
        )
        .bind(tenant_id.0)
        .bind(scope_kind)
        .bind(scope_id)
        .bind(dimension)
        .bind(limit_value)
        .fetch_one(&self.pool)
        .await?;
        Ok(id)
    }

    /// Creates or replaces a quota/rate policy. A limit of `-1` means unlimited.
    /// Removes tenant-scoped quota policies before replacing tenant settings.
    pub async fn clear_tenant_quota_policies(
        &self,
        tenant_id: sap_domain::TenantId,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "DELETE FROM quota_policies WHERE tenant_id = $1 \
             AND scope_kind = 'tenant' AND scope_id = $2",
        )
        .bind(tenant_id.0)
        .bind(tenant_id.to_string())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn set_quota_policy(
        &self,
        tenant_id: TenantId,
        scope_kind: &str,
        scope_id: &str,
        dimension: &str,
        limit_value: i64,
    ) -> Result<(), StoreError> {
        self.upsert_quota_policy(tenant_id, scope_kind, scope_id, dimension, limit_value)
            .await?;
        Ok(())
    }

    /// Reserves quota at every configured scope before creating work.
    #[allow(clippy::too_many_arguments)]
    pub async fn reserve_quota(
        &self,
        id: Uuid,
        owner: ResourceOwner,
        user_ref: Option<&str>,
        requests: &[QuotaRequest],
        ttl_seconds: i64,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        reserve_quota_in_tx(&mut tx, id, owner, user_ref, requests, ttl_seconds).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Reserves quota and expected tenant spend before creating new work.
    #[allow(clippy::too_many_arguments)]
    pub async fn reserve_quota_with_spend(
        &self,
        id: Uuid,
        owner: ResourceOwner,
        user_ref: Option<&str>,
        requests: &[QuotaRequest],
        ttl_seconds: i64,
        expected_tenant_price_usd: Decimal,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        reserve_quota_in_tx(&mut tx, id, owner, user_ref, requests, ttl_seconds).await?;
        Store::reserve_spend_in_tx(
            &mut tx,
            owner.tenant_id,
            id,
            expected_tenant_price_usd,
            true,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Converts a reservation to usage and writes the audit ledger.
    pub async fn commit_quota(&self, id: Uuid) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        finish_reservation_in_tx(&mut tx, id, true, None).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Releases a reservation without charging usage.
    pub async fn release_quota(&self, id: Uuid) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        finish_reservation_in_tx(&mut tx, id, false, None).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Settles a reservation against actual consumption, replacing the reserved amount.
    pub async fn settle_quota(
        &self,
        id: Uuid,
        requests: &[QuotaRequest],
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        settle_quota_in_tx(&mut tx, id, requests).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Extends an unsettled reservation while its work is still active.
    pub async fn renew_quota(&self, id: Uuid, ttl_seconds: i64) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE quota_reservations \
             SET expires_at = now() + ($2 * interval '1 second') \
             WHERE id = $1 AND state = 'reserved' AND expires_at > now()",
        )
        .bind(id)
        .bind(ttl_seconds)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Releases a bounded batch of expired reservations.
    pub async fn reap_expired_quotas(&self) -> Result<u64, StoreError> {
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM quota_reservations \
             WHERE state = 'reserved' AND expires_at <= now() LIMIT 100",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut released = 0;
        for id in ids {
            self.release_quota(id).await?;
            released += 1;
        }
        Ok(released)
    }

    /// Consumes one fixed-minute rate-limit unit at every configured scope.
    pub async fn check_rate_limit(
        &self,
        owner: ResourceOwner,
        user_ref: Option<&str>,
        dimension: &str,
    ) -> Result<RateLimitDecision, StoreError> {
        let mut tx = self.pool.begin().await?;
        let scopes = quota_scopes(owner, user_ref);
        let mut rows = Vec::new();
        for (scope_kind, scope_id) in &scopes {
            let limit: Option<i64> = sqlx::query_scalar(
                "SELECT limit_value FROM quota_policies \
                 WHERE tenant_id = $1 AND scope_kind = $2 AND scope_id = $3 \
                   AND dimension = $4",
            )
            .bind(owner.tenant_id.0)
            .bind(scope_kind)
            .bind(scope_id)
            .bind(dimension)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(limit) = limit.filter(|value| *value >= 0) else {
                continue;
            };
            sqlx::query(
                "INSERT INTO rate_limit_counters \
                 (tenant_id, scope_kind, scope_id, dimension, window_start) \
                 VALUES ($1, $2, $3, $4, date_trunc('minute', now())) \
                 ON CONFLICT DO NOTHING",
            )
            .bind(owner.tenant_id.0)
            .bind(scope_kind)
            .bind(scope_id)
            .bind(dimension)
            .execute(&mut *tx)
            .await?;
            let used: i64 = sqlx::query_scalar(
                "SELECT used FROM rate_limit_counters \
                 WHERE tenant_id = $1 AND scope_kind = $2 AND scope_id = $3 \
                   AND dimension = $4 AND window_start = date_trunc('minute', now()) \
                 FOR UPDATE",
            )
            .bind(owner.tenant_id.0)
            .bind(scope_kind)
            .bind(scope_id)
            .bind(dimension)
            .fetch_one(&mut *tx)
            .await?;
            if used >= limit {
                tx.rollback().await?;
                return Ok(RateLimitDecision::Limited);
            }
            rows.push(((*scope_kind).to_owned(), scope_id.clone()));
        }
        for (scope_kind, scope_id) in rows {
            sqlx::query(
                "UPDATE rate_limit_counters SET used = used + 1 \
                 WHERE tenant_id = $1 AND scope_kind = $2 AND scope_id = $3 \
                   AND dimension = $4 AND window_start = date_trunc('minute', now())",
            )
            .bind(owner.tenant_id.0)
            .bind(&scope_kind)
            .bind(&scope_id)
            .bind(dimension)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(RateLimitDecision::Allowed)
    }
}

/// Reserves quota at every configured scope inside an existing transaction.
pub async fn reserve_quota_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
    owner: ResourceOwner,
    user_ref: Option<&str>,
    requests: &[QuotaRequest],
    ttl_seconds: i64,
) -> Result<(), StoreError> {
    if ttl_seconds <= 0 {
        return Err(StoreError::Validation(
            "reservation ttl must be positive".into(),
        ));
    }
    let active: Option<bool> =
        sqlx::query_scalar("SELECT state = 'active' FROM tenants WHERE id = $1 FOR SHARE")
            .bind(owner.tenant_id.0)
            .fetch_optional(&mut **tx)
            .await?;
    if active != Some(true) {
        return Err(StoreError::Forbidden("tenant is not active".into()));
    }
    sqlx::query(
        "INSERT INTO quota_reservations \
         (id, tenant_id, app_id, user_ref, state, expires_at) \
         VALUES ($1, $2, $3, $4, 'reserved', now() + ($5 * interval '1 second'))",
    )
    .bind(id)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .bind(user_ref)
    .bind(ttl_seconds)
    .execute(&mut **tx)
    .await?;

    let scopes = quota_scopes(owner, user_ref);
    for request in requests {
        if request.amount < 0 {
            return Err(StoreError::Validation(
                "quota amount must not be negative".into(),
            ));
        }
        let window = window_kind(&request.dimension);
        for (scope_kind, scope_id) in &scopes {
            let limit: Option<i64> = sqlx::query_scalar(
                "SELECT limit_value FROM quota_policies \
                 WHERE tenant_id = $1 AND scope_kind = $2 AND scope_id = $3 \
                   AND dimension = $4",
            )
            .bind(owner.tenant_id.0)
            .bind(scope_kind)
            .bind(scope_id)
            .bind(&request.dimension)
            .fetch_optional(&mut **tx)
            .await?;
            let Some(limit) = limit else { continue };
            if limit < 0 {
                continue;
            }
            ensure_usage_row(
                tx,
                owner.tenant_id,
                scope_kind,
                scope_id,
                &request.dimension,
                window,
            )
            .await?;
            let row = sqlx::query(
                "SELECT used, reserved FROM quota_usage \
                 WHERE tenant_id = $1 AND scope_kind = $2 AND scope_id = $3 \
                   AND dimension = $4 AND window_start = CASE WHEN $5 = 'month' THEN date_trunc('month', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' ELSE to_timestamp(0) END \
                 FOR UPDATE",
            )
            .bind(owner.tenant_id.0)
            .bind(scope_kind)
            .bind(scope_id)
            .bind(&request.dimension)
            .bind(window)
            .fetch_one(&mut **tx)
            .await?;
            let used: i64 = row.try_get("used")?;
            let reserved: i64 = row.try_get("reserved")?;
            if used.saturating_add(reserved).saturating_add(request.amount) > limit {
                return Err(StoreError::QuotaExceeded {
                    dimension: request.dimension.clone(),
                    retry_at: retry_at(window),
                    hard: limit == 0,
                });
            }
            sqlx::query(
                "UPDATE quota_usage SET reserved = reserved + $6 \
                 WHERE tenant_id = $1 AND scope_kind = $2 AND scope_id = $3 \
                   AND dimension = $4 AND window_start = CASE WHEN $5 = 'month' THEN date_trunc('month', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' ELSE to_timestamp(0) END",
            )
            .bind(owner.tenant_id.0)
            .bind(scope_kind)
            .bind(scope_id)
            .bind(&request.dimension)
            .bind(window)
            .bind(request.amount)
            .execute(&mut **tx)
            .await?;
            sqlx::query(
                "INSERT INTO quota_reservation_items \
                 (reservation_id, scope_kind, scope_id, dimension, window_start, amount) \
                 VALUES ($1, $2, $3, $4, CASE WHEN $5 = 'month' THEN date_trunc('month', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' ELSE to_timestamp(0) END, $6) \
                 ON CONFLICT DO NOTHING",
            )
            .bind(id)
            .bind(scope_kind)
            .bind(scope_id)
            .bind(&request.dimension)
            .bind(window)
            .bind(request.amount)
            .execute(&mut **tx)
            .await?;
        }
    }
    Ok(())
}

/// Reserves quota and expected tenant spend inside an existing transaction.
#[allow(clippy::too_many_arguments)]
pub async fn reserve_quota_in_tx_with_spend(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
    owner: ResourceOwner,
    user_ref: Option<&str>,
    requests: &[QuotaRequest],
    ttl_seconds: i64,
    expected_tenant_price_usd: Decimal,
) -> Result<(), StoreError> {
    reserve_quota_in_tx(tx, id, owner, user_ref, requests, ttl_seconds).await?;
    Store::reserve_spend_in_tx(tx, owner.tenant_id, id, expected_tenant_price_usd, true).await?;
    Ok(())
}

pub(crate) async fn settle_quota_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
    requests: &[QuotaRequest],
) -> Result<(), StoreError> {
    finish_reservation_in_tx(tx, id, true, Some(requests)).await
}

async fn finish_reservation_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
    commit: bool,
    actual: Option<&[QuotaRequest]>,
) -> Result<(), StoreError> {
    let row = sqlx::query(
        "SELECT tenant_id, state FROM quota_reservations \
         WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(|| StoreError::NotFound("quota reservation not found".into()))?;
    let state: String = row.try_get("state")?;
    if state != "reserved" {
        return Ok(());
    }
    let tenant: Uuid = row.try_get("tenant_id")?;
    if commit {
        if let Some(requests) = actual {
            let items = sqlx::query(
                "SELECT scope_kind, scope_id, dimension, window_start::text AS window_start, amount \
                 FROM quota_reservation_items WHERE reservation_id = $1",
            )
            .bind(id)
            .fetch_all(&mut **tx)
            .await?;
            for item in items {
                let scope_kind: String = item.try_get("scope_kind")?;
                let scope_id: String = item.try_get("scope_id")?;
                let dimension: String = item.try_get("dimension")?;
                let window_start: String = item.try_get("window_start")?;
                let old_amount: i64 = item.try_get("amount")?;
                let amount = requests
                    .iter()
                    .find(|request| request.dimension == dimension)
                    .map_or(old_amount, |request| request.amount);
                sqlx::query(
                    "UPDATE quota_usage u \
                     SET reserved = GREATEST(u.reserved - $5, 0), used = u.used + $6 \
                     WHERE u.tenant_id = $1 AND u.scope_kind = $2 AND u.scope_id = $3 \
                       AND u.dimension = $4 AND u.window_start = $7::text::timestamptz",
                )
                .bind(tenant)
                .bind(&scope_kind)
                .bind(&scope_id)
                .bind(&dimension)
                .bind(old_amount)
                .bind(amount)
                .bind(&window_start)
                .execute(&mut **tx)
                .await?;
                sqlx::query(
                    "UPDATE quota_reservation_items SET amount = $6 \
                     WHERE reservation_id = $1 AND scope_kind = $2 AND scope_id = $3 \
                       AND dimension = $4 AND window_start = $5::text::timestamptz",
                )
                .bind(id)
                .bind(&scope_kind)
                .bind(&scope_id)
                .bind(&dimension)
                .bind(&window_start)
                .bind(amount)
                .execute(&mut **tx)
                .await?;
            }
        } else {
            sqlx::query(
                "UPDATE quota_usage u \
                 SET reserved = u.reserved - i.amount, used = u.used + i.amount \
                 FROM quota_reservation_items i \
                 WHERE i.reservation_id = $1 AND u.tenant_id = $2 \
                   AND u.scope_kind = i.scope_kind AND u.scope_id = i.scope_id \
                   AND u.dimension = i.dimension AND u.window_start = i.window_start",
            )
            .bind(id)
            .bind(tenant)
            .execute(&mut **tx)
            .await?;
        }
    } else {
        sqlx::query(
            "UPDATE quota_usage u \
             SET reserved = u.reserved - i.amount \
             FROM quota_reservation_items i \
             WHERE i.reservation_id = $1 AND u.tenant_id = $2 \
               AND u.scope_kind = i.scope_kind AND u.scope_id = i.scope_id \
               AND u.dimension = i.dimension AND u.window_start = i.window_start",
        )
        .bind(id)
        .bind(tenant)
        .execute(&mut **tx)
        .await?;
    }
    sqlx::query("UPDATE quota_reservations SET state = $2 WHERE id = $1")
        .bind(id)
        .bind(if commit { "committed" } else { "released" })
        .execute(&mut **tx)
        .await?;
    Ok(())
}

fn quota_scopes(owner: ResourceOwner, user_ref: Option<&str>) -> Vec<(&'static str, String)> {
    let mut scopes = vec![
        ("tenant", owner.tenant_id.to_string()),
        ("app", owner.app_id.to_string()),
    ];
    if let Some(user_ref) = user_ref {
        scopes.push(("user", format!("{}:{user_ref}", owner.app_id)));
    }
    scopes
}

fn window_kind(dimension: &str) -> &'static str {
    if dimension.ends_with("_month") {
        "month"
    } else {
        "current"
    }
}

fn retry_at(window: &str) -> Option<String> {
    if window == "month" {
        Some("start of next UTC month".into())
    } else {
        None
    }
}

async fn ensure_usage_row(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant_id: TenantId,
    scope_kind: &str,
    scope_id: &str,
    dimension: &str,
    window: &str,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO quota_usage \
         (tenant_id, scope_kind, scope_id, dimension, window_start) \
         VALUES ($1, $2, $3, $4, CASE WHEN $5 = 'month' THEN date_trunc('month', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' ELSE to_timestamp(0) END) \
         ON CONFLICT DO NOTHING",
    )
    .bind(tenant_id.0)
    .bind(scope_kind)
    .bind(scope_id)
    .bind(dimension)
    .bind(window)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
