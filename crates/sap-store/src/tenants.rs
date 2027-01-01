//! Tenant lifecycle, deployment default limits, and tenant credentials.

use std::collections::BTreeSet;

use sap_domain::{ApiKeyId, AudioObject, AudioObjectId, PrincipalId, TenantId, TenantState};
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use crate::{Store, StoreError};

/// A tenant and its lifecycle state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantRecord {
    /// Tenant identifier.
    pub id: TenantId,
    /// Display name.
    pub name: String,
    /// Current lifecycle state.
    pub state: TenantState,
    /// Creation timestamp.
    pub created_at: String,
    /// Last lifecycle update timestamp.
    pub updated_at: String,
}

/// Stored audio objects that must be removed before tenant rows are deleted.
#[derive(Debug, Clone, Default)]
pub struct TenantDeletionPlan {
    /// Retained audio objects.
    pub audio: Vec<AudioObject>,
    /// Staged session chunks by destination.
    pub chunk_keys: Vec<(String, String)>,
}

impl TenantDeletionPlan {
    /// Returns every storage location that must be removed.
    #[must_use]
    pub fn keys(&self) -> BTreeSet<(String, String)> {
        let mut keys = self
            .audio
            .iter()
            .map(|object| (object.destination.clone(), object.object_key.clone()))
            .collect::<BTreeSet<_>>();
        keys.extend(self.chunk_keys.iter().cloned());
        keys
    }
}

/// Non-secret metadata for an issued tenant API key.
#[derive(Debug, Clone)]
pub struct ApiKeyMetadata {
    /// API key identifier.
    pub id: ApiKeyId,
    /// Principal that owns the key.
    pub principal_id: PrincipalId,
    /// Credential role.
    pub role: String,
    /// Allowed scopes.
    pub scopes: Vec<String>,
    /// Optional expiry timestamp.
    pub expires_at: Option<String>,
    /// Revocation timestamp, when revoked.
    pub revoked_at: Option<String>,
    /// Creation timestamp.
    pub created_at: String,
    /// Last authentication timestamp.
    pub last_used_at: Option<String>,
}

fn tenant_from_row(row: &sqlx::postgres::PgRow) -> Result<TenantRecord, StoreError> {
    let state: String = row.try_get("state")?;
    Ok(TenantRecord {
        id: TenantId(row.try_get("id")?),
        name: row.try_get("name")?,
        state: TenantState::parse(&state)
            .ok_or_else(|| StoreError::InvalidData(format!("invalid tenant state '{state}'")))?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn validate_defaults(defaults: &[(String, i64)]) -> Result<(), StoreError> {
    for (dimension, limit) in defaults {
        if dimension.trim().is_empty() || *limit < -1 {
            return Err(StoreError::Validation(
                "invalid tenant default limit".into(),
            ));
        }
    }
    Ok(())
}

async fn defaults_in_tx(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<Vec<(String, i64)>, StoreError> {
    let rows =
        sqlx::query("SELECT dimension, limit_value FROM tenant_default_limits ORDER BY dimension")
            .fetch_all(&mut **tx)
            .await?;
    rows.into_iter()
        .map(|row| Ok((row.try_get("dimension")?, row.try_get("limit_value")?)))
        .collect()
}

pub(crate) async fn create_tenant_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: TenantId,
    name: &str,
    state: TenantState,
    defaults: Option<&[(String, i64)]>,
) -> Result<TenantRecord, StoreError> {
    if name.trim().is_empty() || name.chars().count() > 200 {
        return Err(StoreError::Validation(
            "tenant name must contain 1 to 200 characters".into(),
        ));
    }
    if !matches!(state, TenantState::Pending | TenantState::Active) {
        return Err(StoreError::Validation(
            "new tenant state must be pending or active".into(),
        ));
    }
    let defaults = match defaults {
        Some(defaults) => {
            validate_defaults(defaults)?;
            defaults.to_vec()
        }
        None => defaults_in_tx(tx).await?,
    };
    let row = sqlx::query(
        "INSERT INTO tenants (id, name, state) VALUES ($1, $2, $3) \
         RETURNING id, name, state, created_at::text AS created_at, \
                   updated_at::text AS updated_at",
    )
    .bind(id.0)
    .bind(name)
    .bind(state.as_str())
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| crate::map_constraint_error(error, "tenant name already exists"))?;
    let tenant = tenant_from_row(&row)?;
    let principal_id = PrincipalId::new();
    sqlx::query("INSERT INTO principals (id, tenant_id, kind) VALUES ($1, $2, 'tenant_admin')")
        .bind(principal_id.0)
        .bind(id.0)
        .execute(&mut **tx)
        .await?;
    crate::spend::initialize_tenant_spend_tx(tx, id, chrono::Utc::now()).await?;
    for (dimension, limit) in defaults {
        sqlx::query(
            "INSERT INTO quota_policies \
             (tenant_id, scope_kind, scope_id, dimension, limit_value) \
             VALUES ($1, 'tenant', $2, $3, $4)",
        )
        .bind(id.0)
        .bind(id.to_string())
        .bind(&dimension)
        .bind(limit)
        .execute(&mut **tx)
        .await?;
    }
    Ok(tenant)
}

impl Store {
    /// Creates a tenant with the deployment defaults and an active state.
    pub async fn create_tenant(&self, id: TenantId, name: &str) -> Result<(), StoreError> {
        self.create_tenant_with_state(id, name, TenantState::Active)
            .await?;
        Ok(())
    }

    /// Creates a tenant in `state`, applying the current deployment defaults.
    pub async fn create_tenant_with_state(
        &self,
        id: TenantId,
        name: &str,
        state: TenantState,
    ) -> Result<TenantRecord, StoreError> {
        self.create_tenant_with_options(id, name, state, None).await
    }

    /// Creates a tenant in `state` with explicit default limits.
    pub async fn create_tenant_with_defaults(
        &self,
        id: TenantId,
        name: &str,
        state: TenantState,
        defaults: &[(String, i64)],
    ) -> Result<TenantRecord, StoreError> {
        self.create_tenant_with_options(id, name, state, Some(defaults))
            .await
    }

    async fn create_tenant_with_options(
        &self,
        id: TenantId,
        name: &str,
        state: TenantState,
        defaults: Option<&[(String, i64)]>,
    ) -> Result<TenantRecord, StoreError> {
        let mut tx = self.pool.begin().await?;
        let tenant = create_tenant_tx(&mut tx, id, name, state, defaults).await?;
        tx.commit().await?;
        Ok(tenant)
    }

    /// Returns a tenant by identifier.
    pub async fn get_tenant(&self, id: TenantId) -> Result<Option<TenantRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT id, name, state, created_at::text AS created_at, \
                    updated_at::text AS updated_at \
             FROM tenants WHERE id = $1",
        )
        .bind(id.0)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(tenant_from_row).transpose()
    }

    /// Lists tenants in creation order.
    pub async fn list_tenants(&self) -> Result<Vec<TenantRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, name, state, created_at::text AS created_at, \
                    updated_at::text AS updated_at \
             FROM tenants ORDER BY created_at, id",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(tenant_from_row).collect()
    }

    /// Lists tenants with an optional state filter and id cursor.
    pub async fn list_tenants_page(
        &self,
        state: Option<TenantState>,
        cursor: Option<TenantId>,
        limit: i64,
    ) -> Result<Vec<TenantRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, name, state, created_at::text AS created_at, \
                    updated_at::text AS updated_at \
             FROM tenants \
             WHERE ($1::text IS NULL OR state = $1) \
               AND ($2::uuid IS NULL OR id > $2) \
             ORDER BY id LIMIT $3",
        )
        .bind(state.map(TenantState::as_str))
        .bind(cursor.map(|id| id.0))
        .bind(limit.clamp(1, 500) + 1)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(tenant_from_row).collect()
    }

    /// Updates tenant name and/or applies a lifecycle transition.
    pub async fn update_tenant(
        &self,
        id: TenantId,
        name: Option<&str>,
        next: Option<TenantState>,
    ) -> Result<TenantRecord, StoreError> {
        if let Some(name) = name
            && (name.trim().is_empty() || name.chars().count() > 200)
        {
            return Err(StoreError::Validation(
                "tenant name must contain 1 to 200 characters".into(),
            ));
        }
        let mut tx = self.pool.begin().await?;
        let current: Option<String> =
            sqlx::query_scalar("SELECT state FROM tenants WHERE id = $1 FOR UPDATE")
                .bind(id.0)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(current) = current else {
            return Err(StoreError::NotFound("tenant not found".into()));
        };
        if let Some(next) = next {
            let current = TenantState::parse(&current).ok_or_else(|| {
                StoreError::InvalidData(format!("invalid tenant state '{current}'"))
            })?;
            if !current.can_transition_to(next) {
                return Err(StoreError::Conflict(format!(
                    "tenant cannot transition from {} to {}",
                    current.as_str(),
                    next.as_str()
                )));
            }
        }
        let row = sqlx::query(
            "UPDATE tenants SET \
                 name = COALESCE($2, name), \
                 state = COALESCE($3, state), \
                 updated_at = now() \
             WHERE id = $1 \
             RETURNING id, name, state, created_at::text AS created_at, \
                       updated_at::text AS updated_at",
        )
        .bind(id.0)
        .bind(name)
        .bind(next.map(TenantState::as_str))
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| crate::map_constraint_error(error, "tenant name already exists"))?;
        let tenant = tenant_from_row(&row)?;
        if tenant.state != TenantState::Active {
            sqlx::query("DELETE FROM live_tickets WHERE tenant_id = $1")
                .bind(id.0)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM recording_reconnect_tokens WHERE tenant_id = $1")
                .bind(id.0)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(tenant)
    }

    /// Returns a tenant's state, when the tenant exists.
    pub async fn tenant_state(&self, id: TenantId) -> Result<Option<TenantState>, StoreError> {
        let state: Option<String> = sqlx::query_scalar("SELECT state FROM tenants WHERE id = $1")
            .bind(id.0)
            .fetch_optional(&self.pool)
            .await?;
        state
            .map(|state| {
                TenantState::parse(&state).ok_or_else(|| {
                    StoreError::InvalidData(format!("invalid tenant state '{state}'"))
                })
            })
            .transpose()
    }

    /// Returns whether a tenant exists and is active.
    pub async fn tenant_is_active(&self, id: TenantId) -> Result<bool, StoreError> {
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM tenants WHERE id = $1 AND state = 'active')",
        )
        .bind(id.0)
        .fetch_one(&self.pool)
        .await?;
        Ok(active)
    }

    /// Applies a validated lifecycle transition to a tenant.
    pub async fn set_tenant_state(
        &self,
        id: TenantId,
        next: TenantState,
    ) -> Result<TenantRecord, StoreError> {
        let mut tx = self.pool.begin().await?;
        let current: Option<String> =
            sqlx::query_scalar("SELECT state FROM tenants WHERE id = $1 FOR UPDATE")
                .bind(id.0)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(current) = current else {
            return Err(StoreError::NotFound("tenant not found".into()));
        };
        let current = TenantState::parse(&current)
            .ok_or_else(|| StoreError::InvalidData(format!("invalid tenant state '{current}'")))?;
        if !current.can_transition_to(next) {
            return Err(StoreError::Conflict(format!(
                "tenant cannot transition from {} to {}",
                current.as_str(),
                next.as_str()
            )));
        }
        let row = sqlx::query(
            "UPDATE tenants SET state = $2, updated_at = now() WHERE id = $1 \
             RETURNING id, name, state, created_at::text AS created_at, \
                       updated_at::text AS updated_at",
        )
        .bind(id.0)
        .bind(next.as_str())
        .fetch_one(&mut *tx)
        .await?;
        let tenant = tenant_from_row(&row)?;
        if next != TenantState::Active {
            sqlx::query("DELETE FROM live_tickets WHERE tenant_id = $1")
                .bind(id.0)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM recording_reconnect_tokens WHERE tenant_id = $1")
                .bind(id.0)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(tenant)
    }

    /// Replaces the deployment-wide defaults applied to new tenants.
    pub async fn configure_tenant_default_limits(
        &self,
        defaults: &[(String, i64)],
    ) -> Result<(), StoreError> {
        validate_defaults(defaults)?;
        let mut tx = self.pool.begin().await?;
        let dimensions: Vec<String> = defaults.iter().map(|(dim, _)| dim.clone()).collect();
        sqlx::query("DELETE FROM tenant_default_limits WHERE NOT (dimension = ANY($1))")
            .bind(&dimensions)
            .execute(&mut *tx)
            .await?;
        for (dimension, limit) in defaults {
            sqlx::query(
                "INSERT INTO tenant_default_limits (dimension, limit_value) \
                 VALUES ($1, $2) \
                 ON CONFLICT (dimension) DO UPDATE SET \
                     limit_value = EXCLUDED.limit_value, updated_at = now()",
            )
            .bind(dimension)
            .bind(limit)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Sets one deployment-wide default limit for new tenants.
    pub async fn set_tenant_default_limit(
        &self,
        dimension: &str,
        limit_value: i64,
    ) -> Result<(), StoreError> {
        validate_defaults(&[(dimension.to_owned(), limit_value)])?;
        sqlx::query(
            "INSERT INTO tenant_default_limits (dimension, limit_value) \
             VALUES ($1, $2) \
             ON CONFLICT (dimension) DO UPDATE SET \
                 limit_value = EXCLUDED.limit_value, updated_at = now()",
        )
        .bind(dimension)
        .bind(limit_value)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Lists the deployment-wide defaults applied to new tenants.
    pub async fn tenant_default_limits(&self) -> Result<Vec<(String, i64)>, StoreError> {
        let rows = sqlx::query(
            "SELECT dimension, limit_value FROM tenant_default_limits ORDER BY dimension",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| Ok((row.try_get("dimension")?, row.try_get("limit_value")?)))
            .collect()
    }

    /// Returns the single tenant-level administrator principal, creating it if needed.
    pub async fn tenant_admin_principal(
        &self,
        tenant_id: TenantId,
    ) -> Result<Option<PrincipalId>, StoreError> {
        let row =
            sqlx::query("SELECT id FROM principals WHERE tenant_id = $1 AND kind = 'tenant_admin'")
                .bind(tenant_id.0)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row
            .map(|row| row.try_get::<Uuid, _>("id").map(PrincipalId))
            .transpose()?)
    }

    /// Creates a tenant_admin API key for a tenant.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_tenant_admin_key(
        &self,
        tenant_id: TenantId,
        key_id: ApiKeyId,
        secret_hash: &[u8],
        scopes: &[String],
        expires_at: Option<&str>,
    ) -> Result<PrincipalId, StoreError> {
        let mut tx = self.pool.begin().await?;
        let state: Option<String> =
            sqlx::query_scalar("SELECT state FROM tenants WHERE id = $1 FOR UPDATE")
                .bind(tenant_id.0)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(state) = state else {
            return Err(StoreError::NotFound("tenant not found".into()));
        };
        if state == TenantState::Deleting.as_str() {
            return Err(StoreError::Conflict(
                "cannot create credentials for a deleting tenant".into(),
            ));
        }
        let principal_id = if let Some(principal_id) = sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM principals WHERE tenant_id = $1 AND kind = 'tenant_admin'",
        )
        .bind(tenant_id.0)
        .fetch_optional(&mut *tx)
        .await?
        {
            PrincipalId(principal_id)
        } else {
            let principal_id = PrincipalId::new();
            sqlx::query(
                "INSERT INTO principals (id, tenant_id, kind) \
                 VALUES ($1, $2, 'tenant_admin')",
            )
            .bind(principal_id.0)
            .bind(tenant_id.0)
            .execute(&mut *tx)
            .await?;
            principal_id
        };
        sqlx::query(
            "INSERT INTO api_keys (id, principal_id, secret_hash, role, scopes, expires_at) \
             VALUES ($1, $2, $3, 'tenant_admin', $4, $5::text::timestamptz)",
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

    /// Lists tenant_admin keys for a tenant without exposing secrets.
    pub async fn list_tenant_api_keys(
        &self,
        tenant_id: TenantId,
    ) -> Result<Vec<ApiKeyMetadata>, StoreError> {
        let rows = sqlx::query(
            "SELECT k.id, k.principal_id, k.role, k.scopes, \
                    k.expires_at::text AS expires_at, k.revoked_at::text AS revoked_at, \
                    k.created_at::text AS created_at, k.last_used_at::text AS last_used_at \
             FROM api_keys k JOIN principals p ON p.id = k.principal_id \
             WHERE p.tenant_id = $1 AND p.kind = 'tenant_admin' \
             ORDER BY k.created_at, k.id",
        )
        .bind(tenant_id.0)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(ApiKeyMetadata {
                    id: ApiKeyId(row.try_get("id")?),
                    principal_id: PrincipalId(row.try_get("principal_id")?),
                    role: row.try_get("role")?,
                    scopes: row.try_get("scopes")?,
                    expires_at: row.try_get("expires_at")?,
                    revoked_at: row.try_get("revoked_at")?,
                    created_at: row.try_get("created_at")?,
                    last_used_at: row.try_get("last_used_at")?,
                })
            })
            .collect()
    }

    /// Issues a replacement key and keeps the old key valid for `overlap_seconds`.
    pub async fn rotate_api_key(
        &self,
        old_key_id: ApiKeyId,
        new_key_id: ApiKeyId,
        new_secret_hash: &[u8],
        overlap_seconds: i64,
    ) -> Result<bool, StoreError> {
        if overlap_seconds < 0 {
            return Err(StoreError::Validation(
                "rotation overlap must not be negative".into(),
            ));
        }
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT principal_id, revoked_at, \
                    (expires_at IS NOT NULL AND expires_at <= now()) AS expired \
             FROM api_keys WHERE id = $1 FOR UPDATE",
        )
        .bind(old_key_id.0)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Ok(false);
        };
        if row.try_get::<Option<String>, _>("revoked_at")?.is_some() {
            return Err(StoreError::Conflict("key is revoked".into()));
        }
        if row.try_get::<bool, _>("expired")? {
            return Err(StoreError::Conflict("key is expired".into()));
        }
        sqlx::query(
            "INSERT INTO api_keys (id, principal_id, secret_hash, role, scopes, expires_at) \
             SELECT $2, principal_id, $3, role, scopes, expires_at \
             FROM api_keys WHERE id = $1",
        )
        .bind(old_key_id.0)
        .bind(new_key_id.0)
        .bind(new_secret_hash)
        .execute(&mut *tx)
        .await?;
        if overlap_seconds == 0 {
            sqlx::query(
                "UPDATE api_keys SET revoked_at = now(), \
                     expires_at = LEAST(COALESCE(expires_at, now()), now()) \
                 WHERE id = $1",
            )
            .bind(old_key_id.0)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                "UPDATE api_keys SET expires_at = LEAST(\
                     COALESCE(expires_at, now() + ($2 * interval '1 second')), \
                     now() + ($2 * interval '1 second')) \
                 WHERE id = $1",
            )
            .bind(old_key_id.0)
            .bind(overlap_seconds)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Marks a tenant as deleting and returns content that must be removed from storage.
    pub async fn begin_tenant_deletion(
        &self,
        id: TenantId,
    ) -> Result<Option<TenantDeletionPlan>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let current: Option<String> =
            sqlx::query_scalar("SELECT state FROM tenants WHERE id = $1 FOR UPDATE")
                .bind(id.0)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(current) = current else {
            return Ok(None);
        };
        let current = TenantState::parse(&current)
            .ok_or_else(|| StoreError::InvalidData(format!("invalid tenant state '{current}'")))?;
        if current != TenantState::Deleting {
            if !current.can_transition_to(TenantState::Deleting) {
                return Err(StoreError::Conflict(format!(
                    "tenant cannot transition from {} to deleting",
                    current.as_str()
                )));
            }
            sqlx::query("UPDATE tenants SET state = 'deleting', updated_at = now() WHERE id = $1")
                .bind(id.0)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM live_tickets WHERE tenant_id = $1")
                .bind(id.0)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM recording_reconnect_tokens WHERE tenant_id = $1")
                .bind(id.0)
                .execute(&mut *tx)
                .await?;
        }
        let plan = tenant_deletion_plan_tx(&mut tx, id).await?;
        tx.commit().await?;
        Ok(Some(plan))
    }

    /// Deletes tenant content and credentials after storage objects have been removed.
    ///
    /// The tenant row remains in `deleting`, keeping usage, billing, and audit records
    /// addressable. The operation is retryable until it succeeds.
    pub async fn finish_tenant_deletion(
        &self,
        id: TenantId,
        expected_keys: &BTreeSet<(String, String)>,
    ) -> Result<TenantRecord, StoreError> {
        let mut tx = self.pool.begin().await?;
        let current: Option<String> =
            sqlx::query_scalar("SELECT state FROM tenants WHERE id = $1 FOR UPDATE")
                .bind(id.0)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(current) = current else {
            return Err(StoreError::NotFound("tenant not found".into()));
        };
        if current != TenantState::Deleting.as_str() {
            return Err(StoreError::Conflict("tenant is not deleting".into()));
        }
        let plan = tenant_deletion_plan_tx(&mut tx, id).await?;
        if &plan.keys() != expected_keys {
            return Err(StoreError::Conflict(
                "tenant content changed during deletion; retry".into(),
            ));
        }
        for statement in [
            "DELETE FROM live_tickets WHERE tenant_id = $1",
            "DELETE FROM recording_reconnect_tokens WHERE tenant_id = $1",
            "DELETE FROM resource_grants WHERE tenant_id = $1",
            "DELETE FROM webhook_events WHERE tenant_id = $1",
            "DELETE FROM webhook_endpoints WHERE tenant_id = $1",
            "DELETE FROM idempotency_records WHERE tenant_id = $1",
            "DELETE FROM tenant_idempotency_records WHERE tenant_id = $1",
            "DELETE FROM processing_stage_results WHERE tenant_id = $1",
            "DELETE FROM transcripts WHERE tenant_id = $1",
            "DELETE FROM session_jobs WHERE tenant_id = $1",
            "DELETE FROM correction_windows WHERE tenant_id = $1",
            "DELETE FROM recording_events WHERE tenant_id = $1",
            "DELETE FROM recordings WHERE tenant_id = $1",
            "DELETE FROM conversation_turns WHERE tenant_id = $1",
            "DELETE FROM conversations WHERE tenant_id = $1",
            "DELETE FROM tts_requests WHERE tenant_id = $1",
            "DELETE FROM session_drafts WHERE tenant_id = $1",
            "DELETE FROM session_chunks WHERE tenant_id = $1",
            "DELETE FROM jobs WHERE tenant_id = $1",
            "DELETE FROM sessions WHERE tenant_id = $1",
            "DELETE FROM speakers WHERE tenant_id = $1",
            "DELETE FROM audio_objects WHERE tenant_id = $1",
            "DELETE FROM quota_policies WHERE tenant_id = $1",
            "DELETE FROM email_unsubscribe_tokens WHERE tenant_id = $1",
            "DELETE FROM email_message_preferences WHERE tenant_id = $1",
            "DELETE FROM email_verification_tokens WHERE tenant_id = $1 \
                 OR signup_id IN (SELECT id FROM signup_requests WHERE tenant_id = $1)",
            "DELETE FROM signup_requests WHERE tenant_id = $1",
            "DELETE FROM email_contacts WHERE tenant_id = $1",
            "DELETE FROM rate_limit_counters WHERE tenant_id = $1",
            "DELETE FROM oauth_registration_tokens WHERE tenant_id = $1",
            "DELETE FROM oauth_clients WHERE tenant_id = $1",
            "DELETE FROM api_keys WHERE principal_id IN \
                 (SELECT id FROM principals WHERE tenant_id = $1)",
            "DELETE FROM oidc_identities WHERE principal_id IN \
                 (SELECT id FROM principals WHERE tenant_id = $1)",
            "DELETE FROM principals WHERE tenant_id = $1",
            "DELETE FROM apps WHERE tenant_id = $1",
        ] {
            sqlx::query(statement).bind(id.0).execute(&mut *tx).await?;
        }
        let row = sqlx::query(
            "UPDATE tenants SET updated_at = now() WHERE id = $1 \
             RETURNING id, name, state, created_at::text AS created_at, \
                       updated_at::text AS updated_at",
        )
        .bind(id.0)
        .fetch_one(&mut *tx)
        .await?;
        let tenant = tenant_from_row(&row)?;
        tx.commit().await?;
        Ok(tenant)
    }
}

async fn tenant_deletion_plan_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: TenantId,
) -> Result<TenantDeletionPlan, StoreError> {
    let audio_rows = sqlx::query(
        "SELECT id, destination, object_key, media_type, size_bytes \
         FROM audio_objects WHERE tenant_id = $1 ORDER BY id",
    )
    .bind(id.0)
    .fetch_all(&mut **tx)
    .await?;
    let mut audio = Vec::with_capacity(audio_rows.len());
    for row in audio_rows {
        audio.push(AudioObject {
            id: AudioObjectId(row.try_get("id")?),
            destination: row.try_get("destination")?,
            object_key: row.try_get("object_key")?,
            media_type: row.try_get("media_type")?,
            size_bytes: row.try_get("size_bytes")?,
        });
    }
    let chunk_keys = sqlx::query(
        "SELECT s.destination, c.object_key \
         FROM session_chunks c JOIN sessions s ON s.id = c.session_id \
         WHERE c.tenant_id = $1 \
         UNION \
         SELECT s.destination, c.object_key \
         FROM session_audio_cache c JOIN sessions s ON s.id = c.session_id \
         WHERE c.tenant_id = $1 \
         ORDER BY 1, 2",
    )
    .bind(id.0)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .map(|row| Ok((row.try_get("destination")?, row.try_get("object_key")?)))
    .collect::<Result<Vec<_>, StoreError>>()?;
    Ok(TenantDeletionPlan { audio, chunk_keys })
}
