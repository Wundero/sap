use std::future::Future;
use std::pin::Pin;

use sap_domain::ResourceOwner;
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use crate::{Store, StoreError};

const RETENTION: &str = "24 hours";
// Pending external-call claims use a renewable lease. Callers renew it while work is alive.
const PENDING_STALE_AFTER: &str = "5 minutes";

/// Result of trying to claim an idempotency key before an external call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdempotentClaim {
    /// The caller owns the new pending claim and should perform the operation.
    Claimed,
    /// An earlier request already completed with this key.
    Replay(IdempotentResponse),
    /// Another request holds a fresh pending claim for the same key.
    Pending,
}

fn validate_claim(operation: &str, key: &str, fingerprint: &[u8]) -> Result<(), StoreError> {
    if operation.is_empty() {
        return Err(StoreError::Validation(
            "operation name must not be empty".into(),
        ));
    }
    if key.is_empty() || key.chars().count() > 255 {
        return Err(StoreError::Validation(
            "idempotency key must contain between 1 and 255 characters".into(),
        ));
    }
    if fingerprint.is_empty() {
        return Err(StoreError::Validation(
            "request fingerprint must not be empty".into(),
        ));
    }
    Ok(())
}

/// Response produced by an idempotent operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdempotentResponse {
    /// HTTP status recorded for the operation.
    pub status: u16,
    /// Exact response body recorded for the operation.
    pub body: Vec<u8>,
    /// Whether this response came from an earlier request.
    pub replayed: bool,
}

impl Store {
    /// Runs a mutation and its idempotency record in one transaction.
    ///
    /// The key is visible only after commit, so concurrent requests with the same
    /// key wait for the winning transaction and then receive its response.
    pub async fn idempotent<F>(
        &self,
        owner: ResourceOwner,
        operation: &str,
        key: &str,
        fingerprint: &[u8],
        run: F,
    ) -> Result<IdempotentResponse, StoreError>
    where
        F: for<'a> FnOnce(
            &'a mut Transaction<'_, Postgres>,
        ) -> Pin<
            Box<dyn Future<Output = Result<(u16, Vec<u8>), StoreError>> + Send + 'a>,
        >,
    {
        validate_claim(operation, key, fingerprint)?;

        let mut tx = self.pool.begin().await?;
        for _ in 0..2 {
            sqlx::query(
                "DELETE FROM idempotency_records \
                 WHERE tenant_id = $1 AND app_id = $2 AND operation = $3 AND key = $4 \
                   AND expires_at IS NOT NULL AND expires_at <= now()",
            )
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .bind(operation)
            .bind(key)
            .execute(&mut *tx)
            .await?;

            let inserted = sqlx::query(
                "INSERT INTO idempotency_records \
                 (tenant_id, app_id, operation, key, request_hash) \
                 VALUES ($1, $2, $3, $4, $5) \
                 ON CONFLICT (tenant_id, app_id, operation, key) DO NOTHING \
                 RETURNING 1",
            )
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .bind(operation)
            .bind(key)
            .bind(fingerprint)
            .fetch_optional(&mut *tx)
            .await?
            .is_some();

            if inserted {
                let (status, body) = run(&mut tx).await?;
                let status = i16::try_from(status).map_err(|_| {
                    StoreError::Validation("response status must fit in a small integer".into())
                })?;
                sqlx::query(
                    "UPDATE idempotency_records \
                     SET response_status = $5, response_body = $6, completed_at = now(), \
                         expires_at = now() + $7::interval \
                     WHERE tenant_id = $1 AND app_id = $2 AND operation = $3 AND key = $4",
                )
                .bind(owner.tenant_id.0)
                .bind(owner.app_id.0)
                .bind(operation)
                .bind(key)
                .bind(status)
                .bind(&body)
                .bind(RETENTION)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                return Ok(IdempotentResponse {
                    status: u16::try_from(status).unwrap_or(500),
                    body,
                    replayed: false,
                });
            }

            let existing = sqlx::query(
                "SELECT request_hash, response_status, response_body \
                 FROM idempotency_records \
                 WHERE tenant_id = $1 AND app_id = $2 AND operation = $3 AND key = $4 \
                 FOR UPDATE",
            )
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .bind(operation)
            .bind(key)
            .fetch_optional(&mut *tx)
            .await?;

            let Some(row) = existing else {
                continue;
            };
            let stored_hash: Vec<u8> = row.try_get("request_hash")?;
            if stored_hash != fingerprint {
                return Err(StoreError::Conflict(
                    "idempotency key was already used with different input".into(),
                ));
            }
            let status: Option<i16> = row.try_get("response_status")?;
            let body: Option<Vec<u8>> = row.try_get("response_body")?;
            let (Some(status), Some(body)) = (status, body) else {
                return Err(StoreError::Conflict(
                    "idempotency key is still being processed".into(),
                ));
            };
            tx.commit().await?;
            return Ok(IdempotentResponse {
                status: u16::try_from(status).unwrap_or(500),
                body,
                replayed: true,
            });
        }

        Err(StoreError::Conflict(
            "idempotency record changed while the request was waiting".into(),
        ))
    }

    /// Claims a pending idempotency key before a mutation that calls an external service.
    ///
    /// The pending row is committed immediately so concurrent requests observe it.
    /// Completed claims replay their stored response; mismatched input conflicts.
    pub async fn claim_idempotent(
        &self,
        owner: ResourceOwner,
        operation: &str,
        key: &str,
        fingerprint: &[u8],
        claim_token: Uuid,
    ) -> Result<IdempotentClaim, StoreError> {
        validate_claim(operation, key, fingerprint)?;

        let mut tx = self.pool.begin().await?;
        for _ in 0..3 {
            sqlx::query(
                "DELETE FROM idempotency_records \
                 WHERE tenant_id = $1 AND app_id = $2 AND operation = $3 AND key = $4 \
                   AND expires_at IS NOT NULL AND expires_at <= now()",
            )
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .bind(operation)
            .bind(key)
            .execute(&mut *tx)
            .await?;

            let inserted = sqlx::query(
                "INSERT INTO idempotency_records \
                 (tenant_id, app_id, operation, key, request_hash, claim_token, claim_expires_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, now() + $7::interval) \
                 ON CONFLICT (tenant_id, app_id, operation, key) DO NOTHING \
                 RETURNING 1",
            )
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .bind(operation)
            .bind(key)
            .bind(fingerprint)
            .bind(claim_token)
            .bind(PENDING_STALE_AFTER)
            .fetch_optional(&mut *tx)
            .await?
            .is_some();

            if inserted {
                tx.commit().await?;
                return Ok(IdempotentClaim::Claimed);
            }

            let existing = sqlx::query(
                "SELECT request_hash, response_status, response_body, \
                        (claim_expires_at <= now()) AS stale \
                 FROM idempotency_records \
                 WHERE tenant_id = $1 AND app_id = $2 AND operation = $3 AND key = $4 \
                 FOR UPDATE",
            )
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .bind(operation)
            .bind(key)
            .fetch_optional(&mut *tx)
            .await?;

            let Some(row) = existing else {
                continue;
            };
            let stored_hash: Vec<u8> = row.try_get("request_hash")?;
            if stored_hash != fingerprint {
                return Err(StoreError::Conflict(
                    "idempotency key was already used with different input".into(),
                ));
            }
            let status: Option<i16> = row.try_get("response_status")?;
            let body: Option<Vec<u8>> = row.try_get("response_body")?;
            if let (Some(status), Some(body)) = (status, body) {
                tx.commit().await?;
                return Ok(IdempotentClaim::Replay(IdempotentResponse {
                    status: u16::try_from(status).unwrap_or(500),
                    body,
                    replayed: true,
                }));
            }
            let stale: bool = row.try_get("stale")?;
            if stale {
                sqlx::query(
                    "DELETE FROM idempotency_records \
                     WHERE tenant_id = $1 AND app_id = $2 AND operation = $3 AND key = $4 \
                       AND response_status IS NULL",
                )
                .bind(owner.tenant_id.0)
                .bind(owner.app_id.0)
                .bind(operation)
                .bind(key)
                .execute(&mut *tx)
                .await?;
                continue;
            }
            tx.commit().await?;
            return Ok(IdempotentClaim::Pending);
        }

        Err(StoreError::Conflict(
            "idempotency record changed while the request was waiting".into(),
        ))
    }

    /// Completes a pending claim and its mutation in one transaction.
    pub async fn complete_idempotent<F>(
        &self,
        owner: ResourceOwner,
        operation: &str,
        key: &str,
        claim_token: Uuid,
        run: F,
    ) -> Result<IdempotentResponse, StoreError>
    where
        F: for<'a> FnOnce(
            &'a mut Transaction<'_, Postgres>,
        ) -> Pin<
            Box<dyn Future<Output = Result<(u16, Vec<u8>), StoreError>> + Send + 'a>,
        >,
    {
        let mut tx = self.pool.begin().await?;
        let claim = sqlx::query(
            "SELECT 1 FROM idempotency_records \
             WHERE tenant_id = $1 AND app_id = $2 AND operation = $3 AND key = $4 \
               AND claim_token = $5 AND response_status IS NULL \
             FOR UPDATE",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(operation)
        .bind(key)
        .bind(claim_token)
        .fetch_optional(&mut *tx)
        .await?;
        if claim.is_none() {
            return Err(StoreError::Conflict(
                "idempotency claim was lost before completion".into(),
            ));
        }
        let (status, body) = run(&mut tx).await?;
        let status = i16::try_from(status).map_err(|_| {
            StoreError::Validation("response status must fit in a small integer".into())
        })?;
        let updated = sqlx::query(
            "UPDATE idempotency_records \
             SET response_status = $5, response_body = $6, completed_at = now(), \
                 expires_at = now() + $7::interval \
             WHERE tenant_id = $1 AND app_id = $2 AND operation = $3 AND key = $4 \
               AND claim_token = $8 AND response_status IS NULL",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(operation)
        .bind(key)
        .bind(status)
        .bind(&body)
        .bind(RETENTION)
        .bind(claim_token)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::Conflict(
                "idempotency claim was lost before completion".into(),
            ));
        }
        tx.commit().await?;
        Ok(IdempotentResponse {
            status: u16::try_from(status).unwrap_or(500),
            body,
            replayed: false,
        })
    }

    /// Extends a live claim lease while its owner is still doing external work.
    pub async fn renew_idempotent_claim(
        &self,
        owner: ResourceOwner,
        operation: &str,
        key: &str,
        claim_token: Uuid,
    ) -> Result<bool, StoreError> {
        let updated = sqlx::query(
            "UPDATE idempotency_records \
             SET claim_expires_at = now() + $6::interval \
             WHERE tenant_id = $1 AND app_id = $2 AND operation = $3 AND key = $4 \
               AND claim_token = $5 AND response_status IS NULL",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(operation)
        .bind(key)
        .bind(claim_token)
        .bind(PENDING_STALE_AFTER)
        .execute(&self.pool)
        .await?;
        Ok(updated.rows_affected() == 1)
    }

    /// Releases a pending claim after a failed external call.
    pub async fn release_idempotent_claim(
        &self,
        owner: ResourceOwner,
        operation: &str,
        key: &str,
        claim_token: Uuid,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "DELETE FROM idempotency_records \
             WHERE tenant_id = $1 AND app_id = $2 AND operation = $3 AND key = $4 \
               AND claim_token = $5 AND response_status IS NULL",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(operation)
        .bind(key)
        .bind(claim_token)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}
