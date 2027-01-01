//! Tenant, principal, and credential persistence.

use sap_domain::{ApiKeyId, AppId, PrincipalId, TenantId, TenantState};
use sqlx::Row;
use uuid::Uuid;

use crate::{Store, StoreError};

/// An authenticated API credential and the principal that owns it.
#[derive(Debug, Clone)]
pub struct ApiKeyPrincipal {
    /// API key identifier.
    pub key_id: ApiKeyId,
    /// Principal authenticated by the key.
    pub principal_id: PrincipalId,
    /// Tenant, absent for global sysadmin and worker principals.
    pub tenant_id: Option<TenantId>,
    /// App, absent for global sysadmin and worker principals.
    pub app_id: Option<AppId>,
    /// Principal kind.
    pub kind: String,
    /// Current lifecycle state of the principal's tenant.
    pub tenant_state: Option<TenantState>,
    /// Coarse role attached to this credential.
    pub role: String,
    /// Fine-grained operations allowed by this credential.
    pub scopes: Vec<String>,
}

/// An OIDC subject mapped to an existing SAP principal.
#[derive(Debug, Clone)]
pub struct OidcPrincipal {
    /// Principal authenticated by the subject.
    pub principal_id: PrincipalId,
    /// Tenant, absent for global principals.
    pub tenant_id: Option<TenantId>,
    /// App, absent for global principals.
    pub app_id: Option<AppId>,
    /// Principal kind.
    pub kind: String,
    /// Current lifecycle state of the principal's tenant.
    pub tenant_state: Option<TenantState>,
    /// Coarse role attached to this mapping.
    pub role: String,
    /// Fine-grained operations allowed by this mapping.
    pub scopes: Vec<String>,
}

impl Store {
    /// Ensures the fixed local-development tenant, app, and principal exist.
    pub async fn ensure_local_owner(
        &self,
        tenant_id: TenantId,
        app_id: AppId,
        principal_id: PrincipalId,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO tenants (id, name) VALUES ($1, 'local') ON CONFLICT (id) DO NOTHING",
        )
        .bind(tenant_id.0)
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "INSERT INTO apps (id, tenant_id, name) VALUES ($1, $2, 'local') \
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(app_id.0)
        .bind(tenant_id.0)
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "INSERT INTO principals (id, tenant_id, app_id, kind) \
             VALUES ($1, $2, $3, 'app') ON CONFLICT (id) DO NOTHING",
        )
        .bind(principal_id.0)
        .bind(tenant_id.0)
        .bind(app_id.0)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Creates an app and its app principal.
    pub async fn create_app(
        &self,
        id: AppId,
        tenant_id: TenantId,
        name: &str,
    ) -> Result<PrincipalId, StoreError> {
        if name.trim().is_empty() || name.chars().count() > 200 {
            return Err(StoreError::Validation(
                "app name must contain 1 to 200 characters".into(),
            ));
        }
        let mut tx = self.pool.begin().await?;
        sqlx::query("INSERT INTO apps (id, tenant_id, name) VALUES ($1, $2, $3)")
            .bind(id.0)
            .bind(tenant_id.0)
            .bind(name)
            .execute(&mut *tx)
            .await
            .map_err(|error| {
                crate::map_constraint_error(error, "app name already exists in this tenant")
            })?;
        let principal_id = PrincipalId::new();
        sqlx::query(
            "INSERT INTO principals (id, tenant_id, app_id, kind) VALUES ($1, $2, $3, 'app')",
        )
        .bind(principal_id.0)
        .bind(tenant_id.0)
        .bind(id.0)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(principal_id)
    }

    /// Creates a global sysadmin or worker principal.
    pub async fn create_global_principal(&self, kind: &str) -> Result<PrincipalId, StoreError> {
        if !matches!(kind, "sysadmin" | "service") {
            return Err(StoreError::Validation(
                "invalid global principal kind".into(),
            ));
        }
        let id = PrincipalId::new();
        sqlx::query("INSERT INTO principals (id, kind) VALUES ($1, $2)")
            .bind(id.0)
            .bind(kind)
            .execute(&self.pool)
            .await?;
        Ok(id)
    }

    /// Stores a hashed API key for a principal.
    pub async fn create_api_key(
        &self,
        id: ApiKeyId,
        principal_id: PrincipalId,
        secret_hash: &[u8],
        role: &str,
        scopes: &[String],
        expires_at: Option<&str>,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO api_keys (id, principal_id, secret_hash, role, scopes, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6::text::timestamptz)",
        )
        .bind(id.0)
        .bind(principal_id.0)
        .bind(secret_hash)
        .bind(role)
        .bind(scopes)
        .bind(expires_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Resolves an unrevoked, unexpired API key hash to its principal.
    pub async fn authenticate_api_key(
        &self,
        secret_hash: &[u8],
    ) -> Result<Option<ApiKeyPrincipal>, StoreError> {
        let row = sqlx::query(
            "SELECT k.id, k.principal_id, k.role, k.scopes, p.tenant_id, p.app_id, p.kind, \
                    t.state AS tenant_state \
             FROM api_keys k JOIN principals p ON p.id = k.principal_id \
             LEFT JOIN tenants t ON t.id = p.tenant_id \
             WHERE k.secret_hash = $1 AND k.revoked_at IS NULL \
               AND (k.expires_at IS NULL OR k.expires_at > now())",
        )
        .bind(secret_hash)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let key_id: Uuid = row.try_get("id")?;
        sqlx::query("UPDATE api_keys SET last_used_at = now() WHERE id = $1")
            .bind(key_id)
            .execute(&self.pool)
            .await?;
        Ok(Some(ApiKeyPrincipal {
            key_id: ApiKeyId(key_id),
            principal_id: PrincipalId(row.try_get("principal_id")?),
            tenant_id: row.try_get::<Option<Uuid>, _>("tenant_id")?.map(TenantId),
            app_id: row.try_get::<Option<Uuid>, _>("app_id")?.map(AppId),
            kind: row.try_get("kind")?,
            tenant_state: parse_tenant_state(row.try_get::<Option<String>, _>("tenant_state")?)?,
            role: row.try_get("role")?,
            scopes: row.try_get("scopes")?,
        }))
    }

    /// Returns whether a hash identifies an active worker service credential.
    pub async fn verify_worker_key(&self, secret_hash: &[u8]) -> Result<bool, StoreError> {
        let found = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS ( \
                 SELECT 1 FROM api_keys k JOIN principals p ON p.id = k.principal_id \
                 WHERE k.secret_hash = $1 AND k.role = 'worker' AND p.kind = 'service' \
                   AND k.revoked_at IS NULL \
                   AND (k.expires_at IS NULL OR k.expires_at > now()) \
             )",
        )
        .bind(secret_hash)
        .fetch_one(&self.pool)
        .await?;
        Ok(found)
    }

    /// Returns whether a failed-auth source has reached its fixed-minute limit.
    pub async fn auth_failure_limited(&self, key: &str, limit: i64) -> Result<bool, StoreError> {
        let attempts: i64 = sqlx::query_scalar(
            "SELECT COALESCE((SELECT attempts FROM auth_failure_counters \
             WHERE key = $1 AND window_start = date_trunc('minute', now())), 0)",
        )
        .bind(key)
        .fetch_one(&self.pool)
        .await?;
        Ok(attempts >= limit)
    }

    /// Records one failed authentication attempt.
    pub async fn record_auth_failure(&self, key: &str) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO auth_failure_counters (key, window_start, attempts) \
             VALUES ($1, date_trunc('minute', now()), 1) \
             ON CONFLICT (key, window_start) \
             DO UPDATE SET attempts = auth_failure_counters.attempts + 1",
        )
        .bind(key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Revokes an API key and any live tickets minted directly by its principal.
    pub async fn revoke_api_key(&self, id: ApiKeyId) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin().await?;
        let principal_id: Option<Uuid> = sqlx::query_scalar(
            "UPDATE api_keys SET revoked_at = now() WHERE id = $1 AND revoked_at IS NULL \
             RETURNING principal_id",
        )
        .bind(id.0)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(principal_id) = principal_id else {
            return Ok(false);
        };
        sqlx::query("DELETE FROM live_tickets WHERE principal_id = $1")
            .bind(principal_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM recording_reconnect_tokens WHERE principal_id = $1")
            .bind(principal_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Returns the app principal for an app.
    pub async fn app_principal(&self, app_id: AppId) -> Result<Option<PrincipalId>, StoreError> {
        let row = sqlx::query("SELECT id FROM principals WHERE app_id = $1 AND kind = 'app'")
            .bind(app_id.0)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row
            .map(|row| row.try_get::<Uuid, _>("id").map(PrincipalId))
            .transpose()?)
    }

    /// Binds an OIDC subject to an existing app principal.
    pub async fn create_oidc_identity(
        &self,
        issuer: &str,
        subject: &str,
        principal_id: PrincipalId,
        role: &str,
        scopes: &[String],
    ) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO oidc_identities (id, issuer, subject, principal_id, role, scopes) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(Uuid::now_v7())
        .bind(issuer)
        .bind(subject)
        .bind(principal_id.0)
        .bind(role)
        .bind(scopes)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Disables an OIDC subject mapping.
    pub async fn disable_oidc_identity(
        &self,
        issuer: &str,
        subject: &str,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE oidc_identities SET disabled_at = now() \
             WHERE issuer = $1 AND subject = $2 AND disabled_at IS NULL",
        )
        .bind(issuer)
        .bind(subject)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Resolves an enabled OIDC subject mapping.
    pub async fn authenticate_oidc_subject(
        &self,
        issuer: &str,
        subject: &str,
    ) -> Result<Option<OidcPrincipal>, StoreError> {
        let row = sqlx::query(
            "SELECT p.id, p.tenant_id, p.app_id, p.kind, o.role, o.scopes, \
                    t.state AS tenant_state \
             FROM oidc_identities o JOIN principals p ON p.id = o.principal_id \
             LEFT JOIN tenants t ON t.id = p.tenant_id \
             WHERE o.issuer = $1 AND o.subject = $2 AND o.disabled_at IS NULL",
        )
        .bind(issuer)
        .bind(subject)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(OidcPrincipal {
            principal_id: PrincipalId(row.try_get("id")?),
            tenant_id: row.try_get::<Option<Uuid>, _>("tenant_id")?.map(TenantId),
            app_id: row.try_get::<Option<Uuid>, _>("app_id")?.map(AppId),
            kind: row.try_get("kind")?,
            tenant_state: parse_tenant_state(row.try_get::<Option<String>, _>("tenant_state")?)?,
            role: row.try_get("role")?,
            scopes: row.try_get("scopes")?,
        }))
    }

    /// Allows an app to use a configured audio destination.
    pub async fn allow_destination(&self, app_id: AppId, name: &str) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO app_destinations (app_id, destination_name) VALUES ($1, $2) \
             ON CONFLICT DO NOTHING",
        )
        .bind(app_id.0)
        .bind(name)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Checks whether an app may use a configured audio destination.
    pub async fn destination_allowed(&self, app_id: AppId, name: &str) -> Result<bool, StoreError> {
        let row = sqlx::query(
            "SELECT 1 FROM app_destinations WHERE app_id = $1 AND destination_name = $2",
        )
        .bind(app_id.0)
        .bind(name)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.is_some())
    }

    /// Allows an app to use a configured named speaker source.
    pub async fn allow_speaker_source(&self, app_id: AppId, name: &str) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO app_speaker_sources (app_id, source_name) VALUES ($1, $2) \
             ON CONFLICT DO NOTHING",
        )
        .bind(app_id.0)
        .bind(name)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Checks whether an app may use a configured named speaker source.
    pub async fn speaker_source_allowed(
        &self,
        app_id: AppId,
        name: &str,
    ) -> Result<bool, StoreError> {
        let row =
            sqlx::query("SELECT 1 FROM app_speaker_sources WHERE app_id = $1 AND source_name = $2")
                .bind(app_id.0)
                .bind(name)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.is_some())
    }

    /// Records an administrative change.
    pub async fn audit(
        &self,
        actor: PrincipalId,
        action: &str,
        target_type: &str,
        target_id: &str,
        details: serde_json::Value,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO admin_audit \
             (actor_principal_id, action, target_type, target_id, details) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(actor.0)
        .bind(action)
        .bind(target_type)
        .bind(target_id)
        .bind(details)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

fn parse_tenant_state(value: Option<String>) -> Result<Option<TenantState>, StoreError> {
    value
        .map(|state| {
            TenantState::parse(&state)
                .ok_or_else(|| StoreError::InvalidData(format!("invalid tenant state '{state}'")))
        })
        .transpose()
}
