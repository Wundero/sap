use std::future::Future;
use std::pin::Pin;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use sap_domain::ResourceOwner;
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use crate::{Store, StoreError};

const RETENTION: &str = "24 hours";
// Pending external-call claims use a renewable lease. Callers renew it while work is alive.
const PENDING_STALE_AFTER: &str = "5 minutes";
const RESPONSE_PREFIX: &[u8] = b"sap-idem-v1:";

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

fn contains_confidential_field(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => map.iter().any(|(key, child)| {
            matches!(key.as_str(), "key" | "secret" | "token" | "ticket")
                || contains_confidential_field(child)
        }),
        serde_json::Value::Array(items) => items.iter().any(contains_confidential_field),
        _ => false,
    }
}

fn body_is_confidential(body: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(body)
        .is_ok_and(|value| contains_confidential_field(&value))
}

impl Store {
    fn encrypt_idempotent_response(&self, body: &[u8]) -> Result<Vec<u8>, StoreError> {
        let Some(key) = self.webhook_key else {
            if body_is_confidential(body) {
                return Err(StoreError::Configuration(
                    "SAP_WEBHOOK_ENCRYPTION_KEY is required to store confidential idempotent responses"
                        .into(),
                ));
            }
            return Ok(body.to_vec());
        };
        let cipher = Aes256Gcm::new_from_slice(&key)
            .map_err(|error| StoreError::Configuration(error.to_string()))?;
        let nonce_uuid = Uuid::new_v4();
        let nonce_bytes = &nonce_uuid.as_bytes()[..12];
        let nonce = Nonce::try_from(nonce_bytes)
            .map_err(|_| StoreError::InvalidData("invalid idempotency nonce".into()))?;
        let encrypted = cipher
            .encrypt(&nonce, body)
            .map_err(|_| StoreError::InvalidData("failed to encrypt idempotent response".into()))?;
        let mut stored = Vec::with_capacity(RESPONSE_PREFIX.len() + 12 + encrypted.len());
        stored.extend_from_slice(RESPONSE_PREFIX);
        stored.extend_from_slice(&nonce_uuid.as_bytes()[..12]);
        stored.extend_from_slice(&encrypted);
        Ok(stored)
    }

    fn decrypt_idempotent_response(&self, stored: &[u8]) -> Result<Vec<u8>, StoreError> {
        let Some(ciphertext) = stored.strip_prefix(RESPONSE_PREFIX) else {
            if self.webhook_key.is_none() && body_is_confidential(stored) {
                return Err(StoreError::Configuration(
                    "SAP_WEBHOOK_ENCRYPTION_KEY is required to replay confidential idempotent responses"
                        .into(),
                ));
            }
            return Ok(stored.to_vec());
        };
        let Some(key) = self.webhook_key else {
            return Err(StoreError::Configuration(
                "SAP_WEBHOOK_ENCRYPTION_KEY is required to replay confidential idempotent responses"
                    .into(),
            ));
        };
        if ciphertext.len() < 12 {
            return Err(StoreError::InvalidData(
                "invalid encrypted idempotent response".into(),
            ));
        }
        let cipher = Aes256Gcm::new_from_slice(&key)
            .map_err(|error| StoreError::Configuration(error.to_string()))?;
        let nonce = Nonce::try_from(&ciphertext[..12])
            .map_err(|_| StoreError::InvalidData("invalid idempotency nonce".into()))?;
        let plain = cipher
            .decrypt(&nonce, &ciphertext[12..])
            .map_err(|_| StoreError::InvalidData("failed to decrypt idempotent response".into()))?;
        Ok(plain)
    }

    /// Rejects a reused key with different request bytes before request validation.
    ///
    /// A key reused with different request bytes always conflicts, even when the new
    /// payload would otherwise fail semantic validation. Replay still occurs only after
    /// the handler authenticates and validates the matching request.
    pub async fn check_idempotent_conflict(
        &self,
        owner: ResourceOwner,
        operation: &str,
        key: &str,
        fingerprint: &[u8],
    ) -> Result<(), StoreError> {
        validate_claim(operation, key, fingerprint)?;
        let stored_hash: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT request_hash FROM idempotency_records \
             WHERE tenant_id = $1 AND app_id = $2 AND operation = $3 AND key = $4 \
               AND (expires_at IS NULL OR expires_at > now())",
        )
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(operation)
        .bind(key)
        .fetch_optional(&self.pool)
        .await?;
        if stored_hash.is_some_and(|stored| stored != fingerprint) {
            return Err(StoreError::Conflict(
                "idempotency key was already used with different input".into(),
            ));
        }
        Ok(())
    }

    /// Deletes expired completed records and abandoned pending claims.
    pub async fn prune_expired_idempotency(&self) -> Result<u64, StoreError> {
        let result = sqlx::query(
            "DELETE FROM idempotency_records \
             WHERE (expires_at IS NOT NULL AND expires_at <= now()) \
                OR (response_status IS NULL AND claim_expires_at <= now())",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "DELETE FROM tenant_idempotency_records \
             WHERE expires_at IS NOT NULL AND expires_at <= now()",
        )
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Rejects a reused tenant idempotency key with different request bytes.
    pub async fn check_tenant_idempotent_conflict(
        &self,
        tenant_id: sap_domain::TenantId,
        operation: &str,
        key: &str,
        fingerprint: &[u8],
    ) -> Result<(), StoreError> {
        validate_claim(operation, key, fingerprint)?;
        let stored_hash: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT request_hash FROM tenant_idempotency_records \
             WHERE tenant_id = $1 AND operation = $2 AND key = $3 \
               AND (expires_at IS NULL OR expires_at > now())",
        )
        .bind(tenant_id.0)
        .bind(operation)
        .bind(key)
        .fetch_optional(&self.pool)
        .await?;
        if stored_hash.is_some_and(|stored| stored != fingerprint) {
            return Err(StoreError::Conflict(
                "idempotency key was already used with different input".into(),
            ));
        }
        Ok(())
    }

    /// Runs a tenant-scoped mutation and its idempotency record in one transaction.
    pub async fn idempotent_tenant<F>(
        &self,
        tenant_id: sap_domain::TenantId,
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
                "DELETE FROM tenant_idempotency_records \
                 WHERE tenant_id = $1 AND operation = $2 AND key = $3 \
                   AND expires_at IS NOT NULL AND expires_at <= now()",
            )
            .bind(tenant_id.0)
            .bind(operation)
            .bind(key)
            .execute(&mut *tx)
            .await?;

            let inserted = sqlx::query(
                "INSERT INTO tenant_idempotency_records \
                 (tenant_id, operation, key, request_hash) \
                 VALUES ($1, $2, $3, $4) \
                 ON CONFLICT (tenant_id, operation, key) DO NOTHING \
                 RETURNING 1",
            )
            .bind(tenant_id.0)
            .bind(operation)
            .bind(key)
            .bind(fingerprint)
            .fetch_optional(&mut *tx)
            .await?
            .is_some();

            if inserted {
                let (status, body) = run(&mut tx).await?;
                let stored_body = self.encrypt_idempotent_response(&body)?;
                let status = i16::try_from(status).map_err(|_| {
                    StoreError::Validation("response status must fit in a small integer".into())
                })?;
                sqlx::query(
                    "UPDATE tenant_idempotency_records \
                     SET response_status = $4, response_body = $5, completed_at = now(), \
                         expires_at = now() + $6::interval \
                     WHERE tenant_id = $1 AND operation = $2 AND key = $3",
                )
                .bind(tenant_id.0)
                .bind(operation)
                .bind(key)
                .bind(status)
                .bind(&stored_body)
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
                 FROM tenant_idempotency_records \
                 WHERE tenant_id = $1 AND operation = $2 AND key = $3 \
                 FOR UPDATE",
            )
            .bind(tenant_id.0)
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
            let body = self.decrypt_idempotent_response(&body)?;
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
                let stored_body = self.encrypt_idempotent_response(&body)?;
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
                .bind(&stored_body)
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
            let body = self.decrypt_idempotent_response(&body)?;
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
                let body = self.decrypt_idempotent_response(&body)?;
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
        let stored_body = self.encrypt_idempotent_response(&body)?;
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
        .bind(&stored_body)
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
