//! Recording capability resolution, reconnect tokens, and handshake counters.

use sap_domain::{AppId, PrincipalId, ResourceKind, ResourceOwner, TenantId, TenantState};
use sqlx::Row;
use uuid::Uuid;

use crate::{ConsumedTicket, Store, StoreError};

/// A validated reconnect token and the connection identity it resumes.
#[derive(Debug, Clone)]
pub struct ReconnectTokenRecord {
    /// Token identifier.
    pub token_id: Uuid,
    /// Grant identifier when the token was backed by a delegated grant.
    pub grant_id: Option<Uuid>,
    /// Principal that originally authenticated the session.
    pub principal_id: PrincipalId,
    /// Owning tenant and app.
    pub owner: ResourceOwner,
    /// Bound resource kind.
    pub resource_kind: ResourceKind,
    /// Bound resource identifier.
    pub resource_id: Uuid,
    /// Recording or conversation session bound to the token.
    pub session_id: Uuid,
    /// Exact bound operation.
    pub operation: String,
    /// Current lifecycle state of the owning tenant.
    pub tenant_state: Option<TenantState>,
    /// App-local user reference, when bound.
    pub user_ref: Option<String>,
    /// Aggregate role for the connection.
    pub role: String,
    /// Allowed scopes for the connection.
    pub scopes: Vec<String>,
    /// Remaining grant lifetime in seconds, absent for app-owned tokens.
    pub expires_in: Option<i64>,
}

/// Result of attempting to consume a reconnect token.
#[derive(Debug, Clone)]
pub enum ReconnectOutcome {
    /// Token was active, matched the target, and was consumed.
    Valid(Box<ReconnectTokenRecord>),
    /// Token had already been consumed and was presented again.
    Reuse {
        /// Session whose connections must be closed.
        session_id: Uuid,
    },
    /// Token was valid but past its offline window.
    Expired,
    /// Token was revoked, missing, wrong-resource, or otherwise unusable.
    Invalid,
}

impl Store {
    /// Resolves a non-consuming HTTP capability for one exact resource and operation.
    pub async fn authenticate_capability(
        &self,
        token_hash: &[u8],
        resource_kind: ResourceKind,
        resource_id: Uuid,
        operation: &str,
    ) -> Result<Option<ConsumedTicket>, StoreError> {
        let row = sqlx::query(
            "SELECT id, grant_id, principal_id, tenant_id, app_id, resource_kind, resource_id, \
                    origin, user_ref, role, scopes \
             FROM live_tickets \
             WHERE ticket_hash = $1 AND resource_kind = $2 AND resource_id = $3 \
               AND operation = $4 AND consumed_at IS NULL AND expires_at > now()",
        )
        .bind(token_hash)
        .bind(resource_kind.as_str())
        .bind(resource_id)
        .bind(operation)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let grant_id: Option<Uuid> = row.try_get("grant_id")?;
        let ticket_origin: Option<String> = row.try_get("origin")?;
        let consumed = if let Some(grant_id) = grant_id {
            let tenant_id: Uuid = row.try_get("tenant_id")?;
            let app_id: Uuid = row.try_get("app_id")?;
            let grant_row = sqlx::query(
                "SELECT g.id, g.tenant_id, g.app_id, g.resource_kind, g.resource_id, \
                        g.user_ref, g.role, g.scopes, p.id AS principal_id, \
                        t.state AS tenant_state, \
                        GREATEST(EXTRACT(EPOCH FROM (g.expires_at - now()))::bigint, 0) \
                            AS expires_in \
                 FROM resource_grants g \
                 JOIN principals p ON p.app_id = g.app_id AND p.kind = 'app' \
                 JOIN tenants t ON t.id = g.tenant_id \
                 WHERE g.id = $1 AND g.tenant_id = $2 AND g.app_id = $3 \
                   AND g.resource_kind = $4 AND g.resource_id = $5 \
                   AND g.revoked_at IS NULL AND g.expires_at > now()",
            )
            .bind(grant_id)
            .bind(tenant_id)
            .bind(app_id)
            .bind(resource_kind.as_str())
            .bind(resource_id)
            .fetch_optional(&self.pool)
            .await?;
            let Some(grant_row) = grant_row else {
                return Ok(None);
            };
            let grant = grant_from_row(&grant_row)?;
            ConsumedTicket {
                grant_id: Some(grant.grant_id),
                principal_id: grant.principal_id,
                owner: grant.owner,
                resource_kind: grant.resource_kind,
                resource_id: grant.resource_id,
                tenant_state: grant.tenant_state,
                user_ref: Some(grant.user_ref),
                role: grant.role,
                scopes: grant.scopes,
                expires_in: Some(grant.expires_in),
                origin: ticket_origin,
            }
        } else {
            let principal_id: Option<Uuid> = row.try_get("principal_id")?;
            let role: Option<String> = row.try_get("role")?;
            let kind: String = row.try_get("resource_kind")?;
            let tenant_id: Uuid = row.try_get("tenant_id")?;
            let tenant_state: Option<String> =
                sqlx::query_scalar("SELECT state FROM tenants WHERE id = $1")
                    .bind(tenant_id)
                    .fetch_optional(&self.pool)
                    .await?;
            ConsumedTicket {
                grant_id: None,
                principal_id: PrincipalId(principal_id.ok_or_else(|| {
                    StoreError::InvalidData("ticket is missing its principal".into())
                })?),
                owner: ResourceOwner {
                    tenant_id: TenantId(tenant_id),
                    app_id: AppId(row.try_get("app_id")?),
                },
                resource_kind: ResourceKind::parse(&kind)
                    .ok_or_else(|| StoreError::InvalidData("invalid resource kind".into()))?,
                resource_id: row.try_get("resource_id")?,
                tenant_state: tenant_state
                    .map(|state| {
                        TenantState::parse(&state).ok_or_else(|| {
                            StoreError::InvalidData(format!("invalid tenant state '{state}'"))
                        })
                    })
                    .transpose()?,
                user_ref: row.try_get("user_ref")?,
                role: role
                    .ok_or_else(|| StoreError::InvalidData("ticket is missing its role".into()))?,
                scopes: row.try_get("scopes")?,
                expires_in: None,
                origin: ticket_origin,
            }
        };
        Ok(Some(consumed))
    }

    /// Stores a hashed reconnect token for one exact session operation.
    #[allow(clippy::too_many_arguments)]
    pub async fn issue_reconnect_token(
        &self,
        token_id: Uuid,
        token_hash: &[u8],
        owner: ResourceOwner,
        principal_id: PrincipalId,
        grant_id: Option<Uuid>,
        resource_kind: ResourceKind,
        resource_id: Uuid,
        session_id: Uuid,
        operation: &str,
        user_ref: Option<&str>,
        role: &str,
        scopes: &[String],
        ttl_seconds: i64,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "INSERT INTO recording_reconnect_tokens \
             (id, token_hash, grant_id, principal_id, tenant_id, app_id, resource_kind, \
              resource_id, session_id, operation, user_ref, role, scopes, expires_at) \
             SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, \
                    now() + ($14 * interval '1 second') \
             WHERE EXISTS (SELECT 1 FROM tenants WHERE id = $5 AND state = 'active')",
        )
        .bind(token_id)
        .bind(token_hash)
        .bind(grant_id)
        .bind(principal_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(resource_kind.as_str())
        .bind(resource_id)
        .bind(session_id)
        .bind(operation)
        .bind(user_ref)
        .bind(role)
        .bind(scopes)
        .bind(ttl_seconds)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Atomically consumes a reconnect token, distinguishing valid, expired, and reuse.
    pub async fn consume_reconnect_token(
        &self,
        token_hash: &[u8],
        resource_kind: ResourceKind,
        resource_id: Uuid,
        operation: &str,
    ) -> Result<ReconnectOutcome, StoreError> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT id, grant_id, principal_id, tenant_id, app_id, resource_kind, resource_id, \
                    session_id, operation, user_ref, role, scopes, \
                    consumed_at IS NOT NULL AS consumed, revoked_at IS NOT NULL AS revoked, \
                    expires_at <= now() AS expired \
             FROM recording_reconnect_tokens \
             WHERE token_hash = $1 FOR UPDATE",
        )
        .bind(token_hash)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Ok(ReconnectOutcome::Invalid);
        };
        let kind: String = row.try_get("resource_kind")?;
        let stored_resource_id: Uuid = row.try_get("resource_id")?;
        let stored_operation: String = row.try_get("operation")?;
        let parsed_kind = ResourceKind::parse(&kind)
            .ok_or_else(|| StoreError::InvalidData("invalid reconnect resource kind".into()))?;
        if parsed_kind != resource_kind
            || stored_resource_id != resource_id
            || stored_operation != operation
        {
            return Ok(ReconnectOutcome::Invalid);
        }
        let session_id: Uuid = row.try_get("session_id")?;
        if row.try_get::<bool, _>("consumed")? {
            return Ok(ReconnectOutcome::Reuse { session_id });
        }
        if row.try_get::<bool, _>("revoked")? {
            return Ok(ReconnectOutcome::Invalid);
        }
        if row.try_get::<bool, _>("expired")? {
            return Ok(ReconnectOutcome::Expired);
        }
        let tenant_id: Uuid = row.try_get("tenant_id")?;
        let tenant_state: Option<String> =
            sqlx::query_scalar("SELECT state FROM tenants WHERE id = $1")
                .bind(tenant_id)
                .fetch_optional(&mut *tx)
                .await?;
        let tenant_state = tenant_state.map(|state| {
            TenantState::parse(&state)
                .ok_or_else(|| StoreError::InvalidData(format!("invalid tenant state '{state}'")))
        });
        let tenant_state = tenant_state.transpose()?;
        if tenant_state != Some(TenantState::Active) {
            return Ok(ReconnectOutcome::Invalid);
        }
        let grant_id: Option<Uuid> = row.try_get("grant_id")?;
        let expires_in = if let Some(grant_id) = grant_id {
            let row = sqlx::query(
                "SELECT g.user_ref, g.role, g.scopes, \
                        GREATEST(EXTRACT(EPOCH FROM (g.expires_at - now()))::bigint, 0) \
                            AS expires_in \
                 FROM resource_grants g \
                 WHERE g.id = $1 AND g.tenant_id = $2 \
                   AND g.resource_kind = $3 AND g.resource_id = $4 \
                   AND g.revoked_at IS NULL AND g.expires_at > now()",
            )
            .bind(grant_id)
            .bind(tenant_id)
            .bind(kind.as_str())
            .bind(stored_resource_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(grant_row) = row else {
                return Ok(ReconnectOutcome::Invalid);
            };
            Some(grant_row.try_get::<i64, _>("expires_in")?)
        } else {
            None
        };
        let token_id: Uuid = row.try_get("id")?;
        sqlx::query(
            "UPDATE recording_reconnect_tokens \
             SET consumed_at = now(), last_used_at = now() WHERE id = $1",
        )
        .bind(token_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(ReconnectOutcome::Valid(Box::new(ReconnectTokenRecord {
            token_id,
            grant_id,
            principal_id: PrincipalId(row.try_get("principal_id")?),
            owner: ResourceOwner {
                tenant_id: TenantId(tenant_id),
                app_id: AppId(row.try_get("app_id")?),
            },
            resource_kind: parsed_kind,
            resource_id: stored_resource_id,
            session_id,
            operation: stored_operation,
            tenant_state,
            user_ref: row.try_get("user_ref")?,
            role: row.try_get("role")?,
            scopes: row.try_get("scopes")?,
            expires_in,
        })))
    }

    /// Extends an active reconnect token's offline window while its connection is alive.
    pub async fn refresh_reconnect_token(
        &self,
        token_hash: &[u8],
        ttl_seconds: i64,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE recording_reconnect_tokens t \
             SET expires_at = now() + ($2 * interval '1 second'), last_used_at = now() \
             WHERE t.token_hash = $1 AND t.consumed_at IS NULL AND t.revoked_at IS NULL \
               AND EXISTS (SELECT 1 FROM tenants te \
                           WHERE te.id = t.tenant_id AND te.state = 'active') \
               AND (t.grant_id IS NULL OR EXISTS ( \
                    SELECT 1 FROM resource_grants g \
                    WHERE g.id = t.grant_id AND g.revoked_at IS NULL AND g.expires_at > now()))",
        )
        .bind(token_hash)
        .bind(ttl_seconds)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Counts one WebSocket handshake against a fixed-minute per-key limit.
    pub async fn consume_ws_handshake(&self, key: &str, limit: i64) -> Result<bool, StoreError> {
        let attempts: i64 = sqlx::query_scalar(
            "INSERT INTO ws_handshake_counters (key, window_start, attempts) \
             VALUES ($1, date_trunc('minute', now()), 1) \
             ON CONFLICT (key, window_start) \
             DO UPDATE SET attempts = ws_handshake_counters.attempts + 1 \
             RETURNING attempts",
        )
        .bind(key)
        .fetch_one(&self.pool)
        .await?;
        Ok(attempts <= limit)
    }
}

fn grant_from_row(row: &sqlx::postgres::PgRow) -> Result<crate::GrantPrincipal, StoreError> {
    let kind: String = row.try_get("resource_kind")?;
    Ok(crate::GrantPrincipal {
        grant_id: row.try_get("id")?,
        principal_id: PrincipalId(row.try_get("principal_id")?),
        owner: ResourceOwner {
            tenant_id: TenantId(row.try_get("tenant_id")?),
            app_id: AppId(row.try_get("app_id")?),
        },
        resource_kind: ResourceKind::parse(&kind)
            .ok_or_else(|| StoreError::InvalidData("invalid resource kind".into()))?,
        resource_id: row.try_get("resource_id")?,
        tenant_state: row
            .try_get::<Option<String>, _>("tenant_state")?
            .map(|state| {
                TenantState::parse(&state).ok_or_else(|| {
                    StoreError::InvalidData(format!("invalid tenant state '{state}'"))
                })
            })
            .transpose()?,
        user_ref: row.try_get("user_ref")?,
        role: row.try_get("role")?,
        scopes: row.try_get("scopes")?,
        expires_in: row.try_get("expires_in")?,
    })
}
