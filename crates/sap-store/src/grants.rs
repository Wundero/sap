//! Delegated resource grants and single-use live tickets.

use sap_domain::{AppId, PrincipalId, ResourceKind, ResourceOwner, TenantId};
use sqlx::Row;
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
    /// App-local user reference.
    pub user_ref: String,
    /// Grant role.
    pub role: String,
    /// Allowed scopes.
    pub scopes: Vec<String>,
    /// Seconds until the grant expires.
    pub expires_in: i64,
}

/// A consumed live ticket bound to a still-active grant.
#[derive(Debug, Clone)]
pub struct ConsumedTicket {
    /// Authenticated grant behind the connection.
    pub grant: GrantPrincipal,
    /// Origin recorded when the ticket was issued.
    pub origin: Option<String>,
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
        if !self
            .resource_owned(owner, resource_kind, resource_id)
            .await?
        {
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
        .execute(&self.pool)
        .await?;
        Ok(true)
    }

    async fn resource_owned(
        &self,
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
            .fetch_one(&self.pool)
            .await?)
    }

    /// Resolves an active grant hash.
    pub async fn authenticate_resource_grant(
        &self,
        secret_hash: &[u8],
    ) -> Result<Option<GrantPrincipal>, StoreError> {
        let row = sqlx::query(
            "SELECT g.id, g.tenant_id, g.app_id, g.resource_kind, g.resource_id, \
                    g.user_ref, g.role, g.scopes, p.id AS principal_id, \
                    GREATEST(EXTRACT(EPOCH FROM (g.expires_at - now()))::bigint, 0) \
                        AS expires_in \
             FROM resource_grants g \
             JOIN principals p ON p.app_id = g.app_id AND p.kind = 'app' \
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
        let result = sqlx::query(
            "UPDATE resource_grants SET revoked_at = now() \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3 AND revoked_at IS NULL",
        )
        .bind(id)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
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
        let result = sqlx::query(
            "INSERT INTO live_tickets \
             (id, grant_id, tenant_id, app_id, resource_kind, resource_id, operation, \
              origin, ticket_hash, expires_at) \
             SELECT $1, g.id, g.tenant_id, g.app_id, g.resource_kind, g.resource_id, $2, $3, \
                    $4, now() + ($5 * interval '1 second') \
             FROM resource_grants g \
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
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Consumes a ticket atomically and resolves its still-active grant.
    pub async fn consume_live_ticket(
        &self,
        ticket_hash: &[u8],
        resource_kind: ResourceKind,
        resource_id: Uuid,
        operation: &str,
        origin: Option<&str>,
    ) -> Result<Option<ConsumedTicket>, StoreError> {
        let row = sqlx::query(
            "UPDATE live_tickets t SET consumed_at = now() \
             FROM resource_grants g \
             WHERE t.ticket_hash = $1 AND t.resource_kind = $2 AND t.resource_id = $3 \
               AND t.operation = $4 AND t.consumed_at IS NULL AND t.expires_at > now() \
               AND (t.origin IS NULL OR t.origin = $5) \
               AND g.id = t.grant_id AND g.revoked_at IS NULL AND g.expires_at > now() \
             RETURNING t.origin, g.id, g.tenant_id, g.app_id, g.resource_kind, g.resource_id, \
                       g.user_ref, g.role, g.scopes, \
                       (SELECT p.id FROM principals p \
                        WHERE p.app_id = g.app_id AND p.kind = 'app') AS principal_id, \
                       GREATEST(EXTRACT(EPOCH FROM (g.expires_at - now()))::bigint, 0) \
                           AS expires_in",
        )
        .bind(ticket_hash)
        .bind(resource_kind.as_str())
        .bind(resource_id)
        .bind(operation)
        .bind(origin)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(ConsumedTicket {
            grant: grant_from_row(&row)?,
            origin: row.try_get("origin")?,
        }))
    }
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
        user_ref: row.try_get("user_ref")?,
        role: row.try_get("role")?,
        scopes: row.try_get("scopes")?,
        expires_in: row.try_get("expires_in")?,
    })
}
