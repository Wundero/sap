//! Delegated resource grants and single-use live tickets.

use sap_domain::{AppId, PrincipalId, ResourceKind, ResourceOwner, TenantId, TenantState};
use sqlx::{PgConnection, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::{Store, StoreError};

/// Authenticated delegated resource grant.
#[derive(Debug, Clone)]
pub struct GrantPrincipal {
    /// Grant identifier.
    pub grant_id: Uuid,
    /// App principal that created the resource.
    pub principal_id: PrincipalId,
    /// Owning tenant and app.
    pub owner: ResourceOwner,
    /// Bound resource kind.
    pub resource_kind: ResourceKind,
    /// Bound resource id.
    pub resource_id: Uuid,
    /// Current lifecycle state of the owning tenant.
    pub tenant_state: Option<TenantState>,
    /// App-local user reference.
    pub user_ref: String,
    /// Grant role.
    pub role: String,
    /// Allowed scopes.
    pub scopes: Vec<String>,
    /// Seconds until the grant expires.
    pub expires_in: i64,
}

/// A consumed live ticket and the connection identity it grants.
#[derive(Debug, Clone)]
pub struct ConsumedTicket {
    /// Grant identifier for grant-backed tickets.
    pub grant_id: Option<Uuid>,
    /// Principal that issued or backs the ticket.
    pub principal_id: PrincipalId,
    /// Owning tenant and app.
    pub owner: ResourceOwner,
    /// Bound resource kind.
    pub resource_kind: ResourceKind,
    /// Bound resource id.
    pub resource_id: Uuid,
    /// Current lifecycle state of the owning tenant.
    pub tenant_state: Option<TenantState>,
    /// App-local user reference, when bound.
    pub user_ref: Option<String>,
    /// Aggregate role for the connection.
    pub role: String,
    /// Allowed scopes for the connection.
    pub scopes: Vec<String>,
    /// Remaining grant lifetime in seconds, absent for app-owned tickets.
    pub expires_in: Option<i64>,
    /// Origin recorded when the ticket was issued.
    pub origin: Option<String>,
}

/// Creates a grant inside an existing transaction when the resource belongs to the app.
#[allow(clippy::too_many_arguments)]
pub async fn create_resource_grant_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    owner: ResourceOwner,
    resource_kind: ResourceKind,
    resource_id: Uuid,
    user_ref: &str,
    role: &str,
    scopes: &[String],
    secret_hash: &[u8],
    ttl_seconds: i64,
) -> Result<bool, StoreError> {
    if !resource_owned_on(&mut *tx, owner, resource_kind, resource_id).await? {
        return Ok(false);
    }
    sqlx::query(
        "INSERT INTO resource_grants \
         (id, secret_hash, tenant_id, app_id, resource_kind, resource_id, user_ref, \
          role, scopes, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, \
                 now() + ($10 * interval '1 second'))",
    )
    .bind(id)
    .bind(secret_hash)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .bind(resource_kind.as_str())
    .bind(resource_id)
    .bind(user_ref)
    .bind(role)
    .bind(scopes)
    .bind(ttl_seconds)
    .execute(&mut **tx)
    .await?;
    Ok(true)
}

async fn resource_owned_on(
    conn: &mut PgConnection,
    owner: ResourceOwner,
    kind: ResourceKind,
    resource_id: Uuid,
) -> Result<bool, StoreError> {
    let query = match kind {
        ResourceKind::Recording => {
            "SELECT EXISTS (SELECT 1 FROM recordings \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3)"
        }
        ResourceKind::Conversation => {
            "SELECT EXISTS (SELECT 1 FROM conversations \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3)"
        }
        ResourceKind::TtsRequest => {
            "SELECT EXISTS (SELECT 1 FROM tts_requests \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3)"
        }
        ResourceKind::Speaker => {
            "SELECT EXISTS (SELECT 1 FROM speakers \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3)"
        }
    };
    Ok(sqlx::query_scalar::<_, bool>(query)
        .bind(resource_id)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .fetch_one(conn)
        .await?)
}

/// Issues a live ticket inside an existing transaction.
#[allow(clippy::too_many_arguments)]
pub async fn issue_live_ticket_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    ticket_hash: &[u8],
    owner: ResourceOwner,
    grant_id: Uuid,
    resource_kind: ResourceKind,
    resource_id: Uuid,
    operation: &str,
    origin: Option<&str>,
    ttl_seconds: i64,
) -> Result<bool, StoreError> {
    let result = sqlx::query(
        "INSERT INTO live_tickets \
         (id, grant_id, principal_id, tenant_id, app_id, resource_kind, resource_id, \
          operation, origin, ticket_hash, expires_at, user_ref, role, scopes) \
         SELECT $1, g.id, p.id, g.tenant_id, g.app_id, g.resource_kind, g.resource_id, \
                $2, $3, $4, now() + ($5 * interval '1 second'), \
                g.user_ref, g.role, g.scopes \
         FROM resource_grants g \
         JOIN principals p ON p.app_id = g.app_id AND p.kind = 'app' \
         WHERE g.id = $6 AND g.tenant_id = $7 AND g.app_id = $8 \
           AND g.resource_kind = $9 AND g.resource_id = $10 \
           AND g.revoked_at IS NULL AND g.expires_at > now()",
    )
    .bind(id)
    .bind(operation)
    .bind(origin)
    .bind(ticket_hash)
    .bind(ttl_seconds)
    .bind(grant_id)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .bind(resource_kind.as_str())
    .bind(resource_id)
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Issues a live ticket bound directly to an app principal inside a transaction.
#[allow(clippy::too_many_arguments)]
pub async fn issue_principal_live_ticket_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    ticket_hash: &[u8],
    owner: ResourceOwner,
    principal_id: PrincipalId,
    resource_kind: ResourceKind,
    resource_id: Uuid,
    operation: &str,
    origin: Option<&str>,
    role: &str,
    scopes: &[String],
    user_ref: Option<&str>,
    ttl_seconds: i64,
) -> Result<bool, StoreError> {
    if !resource_owned_on(&mut *tx, owner, resource_kind, resource_id).await? {
        return Ok(false);
    }
    sqlx::query(
        "INSERT INTO live_tickets \
         (id, grant_id, principal_id, tenant_id, app_id, resource_kind, resource_id, \
          operation, origin, ticket_hash, expires_at, user_ref, role, scopes) \
         VALUES ($1, NULL, $2, $3, $4, $5, $6, $7, $8, $9, \
                 now() + ($10 * interval '1 second'), $11, $12, $13)",
    )
    .bind(id)
    .bind(principal_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .bind(resource_kind.as_str())
    .bind(resource_id)
    .bind(operation)
    .bind(origin)
    .bind(ticket_hash)
    .bind(ttl_seconds)
    .bind(user_ref)
    .bind(role)
    .bind(scopes)
    .execute(&mut **tx)
    .await?;
    Ok(true)
}

impl Store {
    /// Creates a grant when the resource belongs to the app.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_resource_grant(
        &self,
        id: Uuid,
        owner: ResourceOwner,
        resource_kind: ResourceKind,
        resource_id: Uuid,
        user_ref: &str,
        role: &str,
        scopes: &[String],
        secret_hash: &[u8],
        ttl_seconds: i64,
    ) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin().await?;
        let created = create_resource_grant_tx(
            &mut tx,
            id,
            owner,
            resource_kind,
            resource_id,
            user_ref,
            role,
            scopes,
            secret_hash,
            ttl_seconds,
        )
        .await?;
        tx.commit().await?;
        Ok(created)
    }

    async fn resource_owned(
        &self,
        owner: ResourceOwner,
        kind: ResourceKind,
        resource_id: Uuid,
    ) -> Result<bool, StoreError> {
        let mut conn = self.pool.acquire().await?;
        resource_owned_on(&mut conn, owner, kind, resource_id).await
    }

    /// Resolves an active grant hash.
    pub async fn authenticate_resource_grant(
        &self,
        secret_hash: &[u8],
    ) -> Result<Option<GrantPrincipal>, StoreError> {
        let row = sqlx::query(
            "SELECT g.id, g.tenant_id, g.app_id, g.resource_kind, g.resource_id, \
                    g.user_ref, g.role, g.scopes, p.id AS principal_id, \
                    t.state AS tenant_state, \
                    GREATEST(EXTRACT(EPOCH FROM (g.expires_at - now()))::bigint, 0) \
                        AS expires_in \
             FROM resource_grants g \
             JOIN principals p ON p.app_id = g.app_id AND p.kind = 'app' \
             JOIN tenants t ON t.id = g.tenant_id \
             WHERE g.secret_hash = $1 AND g.revoked_at IS NULL AND g.expires_at > now()",
        )
        .bind(secret_hash)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let grant_id: Uuid = row.try_get("id")?;
        sqlx::query("UPDATE resource_grants SET last_used_at = now() WHERE id = $1")
            .bind(grant_id)
            .execute(&self.pool)
            .await?;
        Ok(Some(grant_from_row(&row)?))
    }

    /// Revokes a grant belonging to an app.
    pub async fn revoke_resource_grant(
        &self,
        owner: ResourceOwner,
        id: Uuid,
    ) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin().await?;
        let revoked = revoke_resource_grant_tx(&mut tx, owner, id).await?;
        tx.commit().await?;
        Ok(revoked)
    }

    /// Issues a short-lived ticket for an active app-owned grant.
    #[allow(clippy::too_many_arguments)]
    pub async fn issue_live_ticket(
        &self,
        id: Uuid,
        ticket_hash: &[u8],
        owner: ResourceOwner,
        grant_id: Uuid,
        resource_kind: ResourceKind,
        resource_id: Uuid,
        operation: &str,
        origin: Option<&str>,
        ttl_seconds: i64,
    ) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin().await?;
        let created = issue_live_ticket_tx(
            &mut tx,
            id,
            ticket_hash,
            owner,
            grant_id,
            resource_kind,
            resource_id,
            operation,
            origin,
            ttl_seconds,
        )
        .await?;
        tx.commit().await?;
        Ok(created)
    }

    /// Issues a short-lived ticket bound directly to an app principal.
    #[allow(clippy::too_many_arguments)]
    pub async fn issue_principal_live_ticket(
        &self,
        id: Uuid,
        ticket_hash: &[u8],
        owner: ResourceOwner,
        principal_id: PrincipalId,
        resource_kind: ResourceKind,
        resource_id: Uuid,
        operation: &str,
        origin: Option<&str>,
        role: &str,
        scopes: &[String],
        user_ref: Option<&str>,
        ttl_seconds: i64,
    ) -> Result<bool, StoreError> {
        if !self
            .resource_owned(owner, resource_kind, resource_id)
            .await?
        {
            return Ok(false);
        }
        sqlx::query(
            "INSERT INTO live_tickets \
             (id, grant_id, principal_id, tenant_id, app_id, resource_kind, resource_id, \
              operation, origin, ticket_hash, expires_at, user_ref, role, scopes) \
             VALUES ($1, NULL, $2, $3, $4, $5, $6, $7, $8, $9, \
                     now() + ($10 * interval '1 second'), $11, $12, $13)",
        )
        .bind(id)
        .bind(principal_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(resource_kind.as_str())
        .bind(resource_id)
        .bind(operation)
        .bind(origin)
        .bind(ticket_hash)
        .bind(ttl_seconds)
        .bind(user_ref)
        .bind(role)
        .bind(scopes)
        .execute(&self.pool)
        .await?;
        Ok(true)
    }

    /// Consumes a ticket atomically and resolves its still-active identity.
    pub async fn consume_live_ticket(
        &self,
        ticket_hash: &[u8],
        resource_kind: ResourceKind,
        resource_id: Uuid,
        operation: &str,
        origin: Option<&str>,
    ) -> Result<Option<ConsumedTicket>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT id, grant_id, principal_id, tenant_id, app_id, resource_kind, resource_id, \
                    origin, user_ref, role, scopes \
             FROM live_tickets \
             WHERE ticket_hash = $1 AND resource_kind = $2 AND resource_id = $3 \
               AND operation = $4 AND consumed_at IS NULL AND expires_at > now() \
               AND (origin IS NULL OR origin = $5) \
             FOR UPDATE",
        )
        .bind(ticket_hash)
        .bind(resource_kind.as_str())
        .bind(resource_id)
        .bind(operation)
        .bind(origin)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let ticket_id: Uuid = row.try_get("id")?;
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
                   AND g.revoked_at IS NULL AND g.expires_at > now() \
                 FOR UPDATE OF g",
            )
            .bind(grant_id)
            .bind(tenant_id)
            .bind(app_id)
            .bind(resource_kind.as_str())
            .bind(resource_id)
            .fetch_optional(&mut *tx)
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
                    .fetch_optional(&mut *tx)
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
        sqlx::query("UPDATE live_tickets SET consumed_at = now() WHERE id = $1")
            .bind(ticket_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Some(consumed))
    }
}

/// Revokes a grant inside an existing transaction.
pub async fn revoke_resource_grant_tx(
    tx: &mut Transaction<'_, Postgres>,
    owner: ResourceOwner,
    id: Uuid,
) -> Result<bool, StoreError> {
    let result = sqlx::query(
        "UPDATE resource_grants SET revoked_at = now() \
         WHERE id = $1 AND tenant_id = $2 AND app_id = $3 AND revoked_at IS NULL",
    )
    .bind(id)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .execute(&mut **tx)
    .await?;
    if result.rows_affected() == 1 {
        sqlx::query("DELETE FROM live_tickets WHERE grant_id = $1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        sqlx::query("DELETE FROM recording_reconnect_tokens WHERE grant_id = $1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
    }
    Ok(result.rows_affected() == 1)
}

fn grant_from_row(row: &sqlx::postgres::PgRow) -> Result<GrantPrincipal, StoreError> {
    let kind: String = row.try_get("resource_kind")?;
    Ok(GrantPrincipal {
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
