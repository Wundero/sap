//! Administrative resource queries, credentials, and audit reads.

use sap_domain::{ApiKeyId, AppId, PrincipalId, TenantId};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::{Store, StoreError};

/// Non-secret metadata for any API key including its principal scope.
#[derive(Debug, Clone)]
pub struct AdminKeyRecord {
    /// Key identifier.
    pub id: ApiKeyId,
    /// Principal owning the key.
    pub principal_id: PrincipalId,
    /// Principal kind.
    pub principal_kind: String,
    /// Tenant scope, when any.
    pub tenant_id: Option<TenantId>,
    /// App scope, when any.
    pub app_id: Option<AppId>,
    /// Credential role.
    pub role: String,
    /// Credential scopes.
    pub scopes: Vec<String>,
    /// Optional expiry timestamp.
    pub expires_at: Option<String>,
    /// Revocation timestamp, if revoked.
    pub revoked_at: Option<String>,
    /// Creation timestamp.
    pub created_at: String,
    /// Last authentication timestamp.
    pub last_used_at: Option<String>,
}

/// Filters for listing API keys.
#[derive(Debug, Clone, Default)]
pub struct AdminKeyFilter {
    /// Restrict to a tenant.
    pub tenant_id: Option<TenantId>,
    /// Restrict to an app.
    pub app_id: Option<AppId>,
    /// Restrict to a principal.
    pub principal_id: Option<PrincipalId>,
    /// Restrict to a principal kind.
    pub principal_kind: Option<String>,
    /// Restrict to a credential role.
    pub role: Option<String>,
    /// Exclude global sysadmin credentials.
    pub exclude_admin: bool,
    /// Return keys after this id.
    pub cursor: Option<ApiKeyId>,
    /// Maximum rows to return.
    pub limit: i64,
}

/// An app without its tenant-entered name.
#[derive(Debug, Clone)]
pub struct AppRecord {
    /// App identifier.
    pub id: AppId,
    /// Owning tenant.
    pub tenant_id: TenantId,
    /// App principal, when present.
    pub principal_id: Option<PrincipalId>,
    /// Creation timestamp.
    pub created_at: String,
}

/// An OIDC identity mapping including its stored subject for matching.
#[derive(Debug, Clone)]
pub struct OidcIdentityRecord {
    /// Mapping identifier.
    pub id: Uuid,
    /// Mapped principal.
    pub principal_id: PrincipalId,
    /// Principal tenant, when present.
    pub tenant_id: Option<TenantId>,
    /// Principal app, when present.
    pub app_id: Option<AppId>,
    /// OIDC issuer.
    pub issuer: String,
    /// OIDC subject; never returned by admin responses.
    pub subject: String,
    /// Coarse role.
    pub role: String,
    /// Fine-grained scopes.
    pub scopes: Vec<String>,
    /// Disabled timestamp, when disabled.
    pub disabled_at: Option<String>,
    /// Creation timestamp.
    pub created_at: String,
}

/// A stored quota policy row.
#[derive(Debug, Clone)]
pub struct QuotaPolicyRecord {
    /// Stable row identifier.
    pub id: Uuid,
    /// Owning tenant.
    pub tenant_id: TenantId,
    /// Scope kind (`tenant`, `app`, or `user`).
    pub scope_kind: String,
    /// Stored scope identifier.
    pub scope_id: String,
    /// Quota dimension.
    pub dimension: String,
    /// Limit value (`-1` unlimited).
    pub limit_value: i64,
    /// Creation timestamp.
    pub created_at: String,
}

/// Filters for listing quota policies.
#[derive(Debug, Clone, Default)]
pub struct QuotaPolicyFilter {
    /// Restrict to a tenant.
    pub tenant_id: Option<TenantId>,
    /// Restrict to an app scope.
    pub app_id: Option<AppId>,
    /// Restrict to a scope kind.
    pub scope_kind: Option<String>,
    /// Restrict to a dimension.
    pub dimension: Option<String>,
    /// Return rows after this id.
    pub cursor: Option<Uuid>,
    /// Maximum rows to return.
    pub limit: i64,
}

/// One admin audit row.
#[derive(Debug, Clone)]
pub struct AdminAuditRecord {
    /// Row identifier.
    pub id: i64,
    /// Acting credential principal.
    pub actor_principal_id: Option<PrincipalId>,
    /// Acting API key.
    pub actor_key_id: Option<ApiKeyId>,
    /// Person reported by the trusted admin panel.
    pub reported_actor: Option<String>,
    /// Tenant targeted by the change, when known.
    pub tenant_id: Option<TenantId>,
    /// Action name.
    pub action: String,
    /// Target resource kind.
    pub target_type: String,
    /// Target resource identifier.
    pub target_id: String,
    /// Stored detail payload with before/after values.
    pub details: Value,
    /// Creation timestamp.
    pub created_at: String,
}

/// A new admin audit row.
#[derive(Debug, Clone)]
pub struct NewAdminAudit {
    /// Acting credential principal.
    pub actor_principal_id: PrincipalId,
    /// Acting API key.
    pub actor_key_id: Option<ApiKeyId>,
    /// Person reported by the trusted admin panel.
    pub reported_actor: Option<String>,
    /// Tenant targeted by the change, when known.
    pub tenant_id: Option<TenantId>,
    /// Action name.
    pub action: String,
    /// Target resource kind.
    pub target_type: String,
    /// Target resource identifier.
    pub target_id: String,
    /// Detail payload with before/after values.
    pub details: Value,
}

/// Filters for reading the admin audit log.
#[derive(Debug, Clone, Default)]
pub struct AdminAuditFilter {
    /// Restrict to a tenant.
    pub tenant_id: Option<TenantId>,
    /// Restrict to an action.
    pub action: Option<String>,
    /// Restrict to a target type.
    pub target_type: Option<String>,
    /// Restrict to a target id.
    pub target_id: Option<String>,
    /// Restrict to an actor principal.
    pub actor_principal_id: Option<PrincipalId>,
    /// Restrict to an actor key.
    pub actor_key_id: Option<ApiKeyId>,
    /// Restrict to a reported actor.
    pub reported_actor: Option<String>,
    /// Only rows at or after this timestamp.
    pub after: Option<String>,
    /// Only rows at or before this timestamp.
    pub before: Option<String>,
    /// Return rows with id lower than this cursor.
    pub cursor: Option<i64>,
    /// Maximum rows to return.
    pub limit: i64,
}

fn key_from_row(row: &sqlx::postgres::PgRow) -> Result<AdminKeyRecord, StoreError> {
    Ok(AdminKeyRecord {
        id: ApiKeyId(row.try_get("id")?),
        principal_id: PrincipalId(row.try_get("principal_id")?),
        principal_kind: row.try_get("principal_kind")?,
        tenant_id: row.try_get::<Option<Uuid>, _>("tenant_id")?.map(TenantId),
        app_id: row.try_get::<Option<Uuid>, _>("app_id")?.map(AppId),
        role: row.try_get("role")?,
        scopes: row.try_get("scopes")?,
        expires_at: row.try_get("expires_at")?,
        revoked_at: row.try_get("revoked_at")?,
        created_at: row.try_get("created_at")?,
        last_used_at: row.try_get("last_used_at")?,
    })
}

fn app_from_row(row: &sqlx::postgres::PgRow) -> Result<AppRecord, StoreError> {
    Ok(AppRecord {
        id: AppId(row.try_get("id")?),
        tenant_id: TenantId(row.try_get("tenant_id")?),
        principal_id: row
            .try_get::<Option<Uuid>, _>("principal_id")?
            .map(PrincipalId),
        created_at: row.try_get("created_at")?,
    })
}

fn oidc_from_row(row: &sqlx::postgres::PgRow) -> Result<OidcIdentityRecord, StoreError> {
    Ok(OidcIdentityRecord {
        id: row.try_get("id")?,
        principal_id: PrincipalId(row.try_get("principal_id")?),
        tenant_id: row.try_get::<Option<Uuid>, _>("tenant_id")?.map(TenantId),
        app_id: row.try_get::<Option<Uuid>, _>("app_id")?.map(AppId),
        issuer: row.try_get("issuer")?,
        subject: row.try_get("subject")?,
        role: row.try_get("role")?,
        scopes: row.try_get("scopes")?,
        disabled_at: row.try_get("disabled_at")?,
        created_at: row.try_get("created_at")?,
    })
}

fn quota_from_row(row: &sqlx::postgres::PgRow) -> Result<QuotaPolicyRecord, StoreError> {
    Ok(QuotaPolicyRecord {
        id: row.try_get("id")?,
        tenant_id: TenantId(row.try_get("tenant_id")?),
        scope_kind: row.try_get("scope_kind")?,
        scope_id: row.try_get("scope_id")?,
        dimension: row.try_get("dimension")?,
        limit_value: row.try_get("limit_value")?,
        created_at: row.try_get("created_at")?,
    })
}

fn audit_from_row(row: &sqlx::postgres::PgRow) -> Result<AdminAuditRecord, StoreError> {
    Ok(AdminAuditRecord {
        id: row.try_get("id")?,
        actor_principal_id: row
            .try_get::<Option<Uuid>, _>("actor_principal_id")?
            .map(PrincipalId),
        actor_key_id: row
            .try_get::<Option<Uuid>, _>("actor_key_id")?
            .map(ApiKeyId),
        reported_actor: row.try_get("reported_actor")?,
        tenant_id: row.try_get::<Option<Uuid>, _>("tenant_id")?.map(TenantId),
        action: row.try_get("action")?,
        target_type: row.try_get("target_type")?,
        target_id: row.try_get("target_id")?,
        details: row.try_get("details")?,
        created_at: row.try_get("created_at")?,
    })
}

impl Store {
    /// Creates a global sysadmin principal and its scoped API key atomically.
    pub async fn create_admin_credential(
        &self,
        key_id: ApiKeyId,
        secret_hash: &[u8],
        scopes: &[String],
        expires_at: Option<&str>,
    ) -> Result<PrincipalId, StoreError> {
        let principal_id = PrincipalId::new();
        let mut tx = self.pool.begin().await?;
        sqlx::query("INSERT INTO principals (id, kind) VALUES ($1, 'sysadmin')")
            .bind(principal_id.0)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO api_keys (id, principal_id, secret_hash, role, scopes, expires_at) \
             VALUES ($1, $2, $3, 'sysadmin', $4, $5::text::timestamptz)",
        )
        .bind(key_id.0)
        .bind(principal_id.0)
        .bind(secret_hash)
        .bind(scopes)
        .bind(expires_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(principal_id)
    }

    /// Lists API keys matching the filter in id order.
    pub async fn list_admin_keys(
        &self,
        filter: &AdminKeyFilter,
    ) -> Result<Vec<AdminKeyRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT k.id, k.principal_id, p.kind AS principal_kind, p.tenant_id, \
                    p.app_id, k.role, k.scopes, k.expires_at::text AS expires_at, \
                    k.revoked_at::text AS revoked_at, k.created_at::text AS created_at, \
                    k.last_used_at::text AS last_used_at \
             FROM api_keys k JOIN principals p ON p.id = k.principal_id \
             WHERE ($1::uuid IS NULL OR p.tenant_id = $1) \
               AND ($2::uuid IS NULL OR p.app_id = $2) \
               AND ($3::uuid IS NULL OR k.principal_id = $3) \
               AND ($4::text IS NULL OR p.kind = $4) \
               AND ($5::text IS NULL OR k.role = $5) \
               AND ($6::uuid IS NULL OR k.id > $6) \
               AND (NOT $7::bool OR p.kind <> 'sysadmin') \
             ORDER BY k.id LIMIT $8",
        )
        .bind(filter.tenant_id.map(|id| id.0))
        .bind(filter.app_id.map(|id| id.0))
        .bind(filter.principal_id.map(|id| id.0))
        .bind(filter.principal_kind.as_deref())
        .bind(filter.role.as_deref())
        .bind(filter.cursor.map(|id| id.0))
        .bind(filter.exclude_admin)
        .bind(filter.limit.clamp(1, 500) + 1)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(key_from_row).collect()
    }

    /// Returns one API key metadata row.
    pub async fn get_admin_key(&self, id: ApiKeyId) -> Result<Option<AdminKeyRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT k.id, k.principal_id, p.kind AS principal_kind, p.tenant_id, \
                    p.app_id, k.role, k.scopes, k.expires_at::text AS expires_at, \
                    k.revoked_at::text AS revoked_at, k.created_at::text AS created_at, \
                    k.last_used_at::text AS last_used_at \
             FROM api_keys k JOIN principals p ON p.id = k.principal_id \
             WHERE k.id = $1",
        )
        .bind(id.0)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(key_from_row).transpose()
    }

    /// Updates an active key's scopes and/or expiry.
    pub async fn update_api_key_fields(
        &self,
        id: ApiKeyId,
        scopes: Option<&[String]>,
        expires_at: Option<Option<&str>>,
    ) -> Result<bool, StoreError> {
        let set_scopes = scopes.is_some();
        let set_expires = expires_at.is_some();
        let expires = expires_at.flatten();
        let result = sqlx::query(
            "UPDATE api_keys SET \
                 scopes = CASE WHEN $2 THEN $3::text[] ELSE scopes END, \
                 expires_at = CASE WHEN $4 THEN $5::text::timestamptz ELSE expires_at END \
             WHERE id = $1 AND revoked_at IS NULL",
        )
        .bind(id.0)
        .bind(set_scopes)
        .bind(scopes.unwrap_or(&[]))
        .bind(set_expires)
        .bind(expires)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Lists apps without tenant-entered names.
    pub async fn list_apps_page(
        &self,
        tenant_id: Option<TenantId>,
        cursor: Option<AppId>,
        limit: i64,
    ) -> Result<Vec<AppRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT a.id, a.tenant_id, p.id AS principal_id, \
                    a.created_at::text AS created_at \
             FROM apps a \
             LEFT JOIN principals p ON p.app_id = a.id AND p.kind = 'app' \
             WHERE ($1::uuid IS NULL OR a.tenant_id = $1) \
               AND ($2::uuid IS NULL OR a.id > $2) \
             ORDER BY a.id LIMIT $3",
        )
        .bind(tenant_id.map(|id| id.0))
        .bind(cursor.map(|id| id.0))
        .bind(limit.clamp(1, 500) + 1)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(app_from_row).collect()
    }

    /// Returns one app without its name.
    pub async fn get_app_record(&self, id: AppId) -> Result<Option<AppRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT a.id, a.tenant_id, p.id AS principal_id, \
                    a.created_at::text AS created_at \
             FROM apps a \
             LEFT JOIN principals p ON p.app_id = a.id AND p.kind = 'app' \
             WHERE a.id = $1",
        )
        .bind(id.0)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(app_from_row).transpose()
    }

    /// Renames an app.
    pub async fn update_app_name(&self, id: AppId, name: &str) -> Result<bool, StoreError> {
        if name.trim().is_empty() || name.chars().count() > 200 {
            return Err(StoreError::Validation(
                "app name must contain 1 to 200 characters".into(),
            ));
        }
        let result = sqlx::query("UPDATE apps SET name = $2 WHERE id = $1")
            .bind(id.0)
            .bind(name)
            .execute(&self.pool)
            .await
            .map_err(|error| {
                crate::map_constraint_error(error, "app name already exists in this tenant")
            })?;
        Ok(result.rows_affected() == 1)
    }

    /// Deletes an empty app and its credentials/configuration.
    pub async fn delete_app(&self, id: AppId) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin().await?;
        let exists: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM apps WHERE id = $1 FOR UPDATE")
                .bind(id.0)
                .fetch_optional(&mut *tx)
                .await?;
        if exists.is_none() {
            return Ok(false);
        }
        sqlx::query("DELETE FROM live_tickets WHERE app_id = $1")
            .bind(id.0)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM recording_reconnect_tokens WHERE app_id = $1")
            .bind(id.0)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "DELETE FROM live_tickets WHERE app_id = $1 OR principal_id IN \
                     (SELECT id FROM principals WHERE app_id = $1)",
        )
        .bind(id.0)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM resource_grants WHERE app_id = $1")
            .bind(id.0)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "DELETE FROM api_keys WHERE principal_id IN \
                     (SELECT id FROM principals WHERE app_id = $1)",
        )
        .bind(id.0)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM oidc_identities WHERE principal_id IN \
                     (SELECT id FROM principals WHERE app_id = $1)",
        )
        .bind(id.0)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM quota_policies WHERE scope_kind IN ('app', 'user') \
               AND (scope_id = $1::text OR scope_id LIKE $1::text || ':%')",
        )
        .bind(id.0)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM principals WHERE app_id = $1")
            .bind(id.0)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM apps WHERE id = $1")
            .bind(id.0)
            .execute(&mut *tx)
            .await
            .map_err(|error| crate::map_constraint_error(error, "app still has content"))?;
        tx.commit().await?;
        Ok(true)
    }

    /// Lists allowed audio destinations for an app.
    pub async fn list_app_destinations(
        &self,
        app_id: AppId,
        cursor: Option<String>,
        limit: i64,
    ) -> Result<Vec<String>, StoreError> {
        let rows = sqlx::query_scalar(
            "SELECT destination_name FROM app_destinations \
             WHERE app_id = $1 AND ($2::text IS NULL OR destination_name > $2) \
             ORDER BY destination_name LIMIT $3",
        )
        .bind(app_id.0)
        .bind(cursor)
        .bind(limit.clamp(1, 500) + 1)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Removes an allowed audio destination from an app.
    pub async fn remove_app_destination(
        &self,
        app_id: AppId,
        name: &str,
    ) -> Result<bool, StoreError> {
        let result =
            sqlx::query("DELETE FROM app_destinations WHERE app_id = $1 AND destination_name = $2")
                .bind(app_id.0)
                .bind(name)
                .execute(&self.pool)
                .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Lists allowed speaker sources for an app.
    pub async fn list_app_speaker_sources(
        &self,
        app_id: AppId,
        cursor: Option<String>,
        limit: i64,
    ) -> Result<Vec<String>, StoreError> {
        let rows = sqlx::query_scalar(
            "SELECT source_name FROM app_speaker_sources \
             WHERE app_id = $1 AND ($2::text IS NULL OR source_name > $2) \
             ORDER BY source_name LIMIT $3",
        )
        .bind(app_id.0)
        .bind(cursor)
        .bind(limit.clamp(1, 500) + 1)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Removes an allowed speaker source from an app.
    pub async fn remove_app_speaker_source(
        &self,
        app_id: AppId,
        name: &str,
    ) -> Result<bool, StoreError> {
        let result =
            sqlx::query("DELETE FROM app_speaker_sources WHERE app_id = $1 AND source_name = $2")
                .bind(app_id.0)
                .bind(name)
                .execute(&self.pool)
                .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Binds an OIDC identity mapping and returns its identifier.
    pub async fn create_oidc_identity_record(
        &self,
        issuer: &str,
        subject: &str,
        principal_id: PrincipalId,
        role: &str,
        scopes: &[String],
    ) -> Result<Uuid, StoreError> {
        if issuer.trim().is_empty() || subject.trim().is_empty() {
            return Err(StoreError::Validation(
                "issuer and subject are required".into(),
            ));
        }
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO oidc_identities (id, issuer, subject, principal_id, role, scopes) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(id)
        .bind(issuer)
        .bind(subject)
        .bind(principal_id.0)
        .bind(role)
        .bind(scopes)
        .execute(&self.pool)
        .await
        .map_err(|error| crate::map_constraint_error(error, "identity mapping already exists"))?;
        Ok(id)
    }

    /// Lists OIDC identity mappings without filtering by subject text.
    pub async fn list_oidc_identities(
        &self,
        app_id: Option<AppId>,
        principal_id: Option<PrincipalId>,
        issuer: Option<String>,
        include_disabled: bool,
        cursor: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<OidcIdentityRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT o.id, o.principal_id, p.tenant_id, p.app_id, o.issuer, o.subject, \
                    o.role, o.scopes, o.disabled_at::text AS disabled_at, \
                    o.created_at::text AS created_at \
             FROM oidc_identities o JOIN principals p ON p.id = o.principal_id \
             WHERE ($1::uuid IS NULL OR p.app_id = $1) \
               AND ($2::uuid IS NULL OR o.principal_id = $2) \
               AND ($3::text IS NULL OR o.issuer = $3) \
               AND ($4::bool OR o.disabled_at IS NULL) \
               AND ($5::uuid IS NULL OR o.id > $5) \
             ORDER BY o.id LIMIT $6",
        )
        .bind(app_id.map(|id| id.0))
        .bind(principal_id.map(|id| id.0))
        .bind(issuer)
        .bind(include_disabled)
        .bind(cursor)
        .bind(limit.clamp(1, 500) + 1)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(oidc_from_row).collect()
    }

    /// Returns one OIDC identity mapping.
    pub async fn get_oidc_identity(
        &self,
        id: Uuid,
    ) -> Result<Option<OidcIdentityRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT o.id, o.principal_id, p.tenant_id, p.app_id, o.issuer, o.subject, \
                    o.role, o.scopes, o.disabled_at::text AS disabled_at, \
                    o.created_at::text AS created_at \
             FROM oidc_identities o JOIN principals p ON p.id = o.principal_id \
             WHERE o.id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(oidc_from_row).transpose()
    }

    /// Updates an OIDC identity mapping's role, scopes, or disabled state.
    pub async fn update_oidc_identity(
        &self,
        id: Uuid,
        role: Option<&str>,
        scopes: Option<&[String]>,
        disabled: Option<bool>,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE oidc_identities SET \
                 role = CASE WHEN $2 THEN $3 ELSE role END, \
                 scopes = CASE WHEN $4 THEN $5::text[] ELSE scopes END, \
                 disabled_at = CASE WHEN $6::bool IS NULL THEN disabled_at \
                     WHEN $6::bool THEN COALESCE(disabled_at, now()) \
                     ELSE NULL END \
             WHERE id = $1",
        )
        .bind(id)
        .bind(role.is_some())
        .bind(role.unwrap_or(""))
        .bind(scopes.is_some())
        .bind(scopes.unwrap_or(&[]))
        .bind(disabled)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Deletes an OIDC identity mapping.
    pub async fn delete_oidc_identity(&self, id: Uuid) -> Result<bool, StoreError> {
        let result = sqlx::query("DELETE FROM oidc_identities WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Lists quota policies.
    pub async fn list_quota_policies(
        &self,
        filter: &QuotaPolicyFilter,
    ) -> Result<Vec<QuotaPolicyRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, tenant_id, scope_kind, scope_id, dimension, limit_value, \
                    created_at::text AS created_at \
             FROM quota_policies \
             WHERE ($1::uuid IS NULL OR tenant_id = $1) \
               AND ($2::text IS NULL OR scope_kind = $2) \
               AND ($3::text IS NULL OR dimension = $3) \
               AND ($4::uuid IS NULL OR \
                    (scope_kind IN ('app', 'user') \
                     AND (scope_id = $4::text OR scope_id LIKE $4::text || ':%'))) \
               AND ($5::uuid IS NULL OR id > $5) \
             ORDER BY id LIMIT $6",
        )
        .bind(filter.tenant_id.map(|id| id.0))
        .bind(filter.scope_kind.as_deref())
        .bind(filter.dimension.as_deref())
        .bind(filter.app_id.map(|id| id.0))
        .bind(filter.cursor)
        .bind(filter.limit.clamp(1, 500) + 1)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(quota_from_row).collect()
    }

    /// Finds one quota policy by its natural key.
    pub async fn quota_policy_by_scope(
        &self,
        tenant_id: TenantId,
        scope_kind: &str,
        scope_id: &str,
        dimension: &str,
    ) -> Result<Option<QuotaPolicyRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT id, tenant_id, scope_kind, scope_id, dimension, limit_value, \
                    created_at::text AS created_at \
             FROM quota_policies \
             WHERE tenant_id = $1 AND scope_kind = $2 AND scope_id = $3 \
               AND dimension = $4",
        )
        .bind(tenant_id.0)
        .bind(scope_kind)
        .bind(scope_id)
        .bind(dimension)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(quota_from_row).transpose()
    }

    /// Returns one quota policy.
    pub async fn get_quota_policy(
        &self,
        id: Uuid,
    ) -> Result<Option<QuotaPolicyRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT id, tenant_id, scope_kind, scope_id, dimension, limit_value, \
                    created_at::text AS created_at \
             FROM quota_policies WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(quota_from_row).transpose()
    }

    /// Updates a quota policy's limit value.
    pub async fn update_quota_policy_limit(
        &self,
        id: Uuid,
        limit_value: i64,
    ) -> Result<bool, StoreError> {
        if limit_value < -1 {
            return Err(StoreError::Validation(
                "quota limit must be -1 or greater".into(),
            ));
        }
        let result = sqlx::query("UPDATE quota_policies SET limit_value = $2 WHERE id = $1")
            .bind(id)
            .bind(limit_value)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Deletes a quota policy.
    pub async fn delete_quota_policy(&self, id: Uuid) -> Result<bool, StoreError> {
        let result = sqlx::query("DELETE FROM quota_policies WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Records an administrative change with credential and reported actor detail.
    pub async fn record_admin_audit(&self, entry: &NewAdminAudit) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO admin_audit \
             (actor_principal_id, actor_key_id, reported_actor, tenant_id, \
              action, target_type, target_id, details) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(entry.actor_principal_id.0)
        .bind(entry.actor_key_id.map(|id| id.0))
        .bind(entry.reported_actor.as_deref())
        .bind(entry.tenant_id.map(|id| id.0))
        .bind(&entry.action)
        .bind(&entry.target_type)
        .bind(&entry.target_id)
        .bind(&entry.details)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Lists admin audit rows matching filters, newest first.
    pub async fn list_admin_audit(
        &self,
        filter: &AdminAuditFilter,
    ) -> Result<Vec<AdminAuditRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, actor_principal_id, actor_key_id, reported_actor, tenant_id, \
                    action, target_type, target_id, details, \
                    to_char(created_at AT TIME ZONE 'UTC', \
                        'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at \
             FROM admin_audit \
             WHERE ($1::uuid IS NULL OR tenant_id = $1) \
               AND ($2::text IS NULL OR action = $2) \
               AND ($3::text IS NULL OR target_type = $3) \
               AND ($4::text IS NULL OR target_id = $4) \
               AND ($5::uuid IS NULL OR actor_principal_id = $5) \
               AND ($6::uuid IS NULL OR actor_key_id = $6) \
               AND ($7::text IS NULL OR reported_actor = $7) \
               AND ($8::text IS NULL OR created_at >= $8::text::timestamptz) \
               AND ($9::text IS NULL OR created_at <= $9::text::timestamptz) \
               AND ($10::bigint IS NULL OR id < $10) \
             ORDER BY id DESC LIMIT $11",
        )
        .bind(filter.tenant_id.map(|id| id.0))
        .bind(filter.action.as_deref())
        .bind(filter.target_type.as_deref())
        .bind(filter.target_id.as_deref())
        .bind(filter.actor_principal_id.map(|id| id.0))
        .bind(filter.actor_key_id.map(|id| id.0))
        .bind(filter.reported_actor.as_deref())
        .bind(filter.after.as_deref())
        .bind(filter.before.as_deref())
        .bind(filter.cursor)
        .bind(filter.limit.clamp(1, 200) + 1)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(audit_from_row).collect()
    }
}
