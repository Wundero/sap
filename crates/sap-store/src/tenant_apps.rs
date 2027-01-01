//! Tenant-scoped app management, limits, audit history, and deletion.

use sap_domain::{ApiKeyId, AppId, PrincipalId, TenantId};
use serde_json::Value;
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use crate::{ApiKeyMetadata, Store, StoreError, TenantDeletionPlan};

/// A tenant-owned application and its owning app principal.
#[derive(Debug, Clone)]
pub struct TenantAppRecord {
    /// Application identifier.
    pub id: AppId,
    /// Owning tenant.
    pub tenant_id: TenantId,
    /// Display name, unique within the tenant.
    pub name: String,
    /// Principal that owns app keys and OAuth clients.
    pub principal_id: PrincipalId,
    /// Monotonic version used for conditional updates.
    pub version: i64,
    /// Creation timestamp.
    pub created_at: String,
    /// Last update timestamp.
    pub updated_at: String,
}

/// One quota policy row.
#[derive(Debug, Clone)]
pub struct TenantQuotaPolicyRecord {
    /// `tenant`, `app`, or `user`.
    pub scope_kind: String,
    /// Scope identifier (`tenant_id`, `app_id`, or `app_id:user_ref`).
    pub scope_id: String,
    /// Quota dimension.
    pub dimension: String,
    /// Configured limit; `-1` means unlimited.
    pub limit_value: i64,
}

/// One current-window quota usage row.
#[derive(Debug, Clone)]
pub struct TenantQuotaUsageRecord {
    /// `tenant`, `app`, or `user`.
    pub scope_kind: String,
    /// Scope identifier.
    pub scope_id: String,
    /// Quota dimension.
    pub dimension: String,
    /// Current window start timestamp.
    pub window_start: String,
    /// Settled usage in the current window.
    pub used: i64,
    /// Reserved but unsettled usage in the current window.
    pub reserved: i64,
}

/// One management audit event.
#[derive(Debug, Clone)]
pub struct AdminAuditEvent {
    /// Audit row identifier.
    pub id: i64,
    /// Principal that performed the action, when known.
    pub actor_principal_id: Option<PrincipalId>,
    /// Action name.
    pub action: String,
    /// Target type.
    pub target_type: String,
    /// Target identifier.
    pub target_id: String,
    /// Structured action details.
    pub details: Value,
    /// Creation timestamp.
    pub created_at: String,
}

/// Summary of everything an app deletion removes.
#[derive(Debug, Clone, Default)]
pub struct AppDeletionImpact {
    /// Number of retained audio objects.
    pub audio_objects: i64,
    /// Number of staged session chunks.
    pub session_chunks: i64,
    /// Number of recordings.
    pub recordings: i64,
    /// Number of transcripts.
    pub transcripts: i64,
    /// Number of sessions.
    pub sessions: i64,
    /// Number of jobs.
    pub jobs: i64,
    /// Number of speakers and samples.
    pub speakers: i64,
    /// Number of conversations.
    pub conversations: i64,
    /// Number of TTS requests.
    pub tts_requests: i64,
    /// Number of API keys.
    pub api_keys: i64,
    /// Number of OAuth clients.
    pub oauth_clients: i64,
    /// Number of allowed storage destinations.
    pub destinations: i64,
    /// Number of allowed speaker sources.
    pub speaker_sources: i64,
    /// Number of delegated resource grants.
    pub resource_grants: i64,
    /// Number of webhook endpoints.
    pub webhook_endpoints: i64,
    /// Number of app/user quota policies.
    pub quota_policies: i64,
}

fn app_from_row(row: &sqlx::postgres::PgRow) -> Result<TenantAppRecord, StoreError> {
    Ok(TenantAppRecord {
        id: AppId(row.try_get("id")?),
        tenant_id: TenantId(row.try_get("tenant_id")?),
        name: row.try_get("name")?,
        principal_id: PrincipalId(row.try_get("principal_id")?),
        version: row.try_get("version")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn validate_app_name(name: &str) -> Result<(), StoreError> {
    if name.trim().is_empty() || name.chars().count() > 200 {
        return Err(StoreError::Validation(
            "app name must contain 1 to 200 characters".into(),
        ));
    }
    Ok(())
}

fn unique_violation(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Database(db) if db.code().as_deref() == Some("23505"))
}

/// Creates an app and its app principal inside a transaction.
pub async fn create_tenant_app_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: AppId,
    tenant_id: TenantId,
    name: &str,
) -> Result<TenantAppRecord, StoreError> {
    validate_app_name(name)?;
    let row = sqlx::query(
        "INSERT INTO apps (id, tenant_id, name) VALUES ($1, $2, $3) \
         RETURNING id, tenant_id, name, version, \
                   created_at::text AS created_at, updated_at::text AS updated_at",
    )
    .bind(id.0)
    .bind(tenant_id.0)
    .bind(name)
    .fetch_one(&mut **tx)
    .await;
    let row = match row {
        Ok(row) => row,
        Err(error) if unique_violation(&error) => {
            return Err(StoreError::Conflict(
                "an app with this name already exists in the tenant".into(),
            ));
        }
        Err(error) => return Err(error.into()),
    };
    let principal_id = PrincipalId::new();
    sqlx::query("INSERT INTO principals (id, tenant_id, app_id, kind) VALUES ($1, $2, $3, 'app')")
        .bind(principal_id.0)
        .bind(tenant_id.0)
        .bind(id.0)
        .execute(&mut **tx)
        .await?;
    Ok(TenantAppRecord {
        id,
        tenant_id,
        name: row.try_get("name")?,
        principal_id,
        version: row.try_get("version")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

/// Inserts an API key for an app principal inside a transaction.
#[allow(clippy::too_many_arguments)]
pub async fn create_app_api_key_tx(
    tx: &mut Transaction<'_, Postgres>,
    app_id: AppId,
    key_id: ApiKeyId,
    secret_hash: &[u8],
    role: &str,
    scopes: &[String],
    expires_at: Option<&str>,
) -> Result<PrincipalId, StoreError> {
    let principal_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM principals WHERE app_id = $1 AND kind = 'app' FOR SHARE",
    )
    .bind(app_id.0)
    .fetch_optional(&mut **tx)
    .await?;
    let principal_id =
        PrincipalId(principal_id.ok_or_else(|| StoreError::NotFound("app not found".into()))?);
    sqlx::query(
        "INSERT INTO api_keys (id, principal_id, secret_hash, role, scopes, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6::timestamptz)",
    )
    .bind(key_id.0)
    .bind(principal_id.0)
    .bind(secret_hash)
    .bind(role)
    .bind(scopes)
    .bind(expires_at)
    .execute(&mut **tx)
    .await?;
    Ok(principal_id)
}

/// Records an administrative audit row with credential and reported-actor detail
/// inside an existing transaction.
pub async fn record_admin_audit_tx(
    tx: &mut Transaction<'_, Postgres>,
    entry: &crate::NewAdminAudit,
) -> Result<(), StoreError> {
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
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn app_principal_id(
    tx: &mut Transaction<'_, Postgres>,
    app_id: AppId,
) -> Result<PrincipalId, StoreError> {
    let principal_id: Uuid =
        sqlx::query_scalar("SELECT id FROM principals WHERE app_id = $1 AND kind = 'app'")
            .bind(app_id.0)
            .fetch_one(&mut **tx)
            .await?;
    Ok(PrincipalId(principal_id))
}

impl Store {
    /// Returns a tenant-owned app by identifier.
    pub async fn get_tenant_app(
        &self,
        tenant_id: TenantId,
        app_id: AppId,
    ) -> Result<Option<TenantAppRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT a.id, a.tenant_id, a.name, a.version, \
                    a.created_at::text AS created_at, a.updated_at::text AS updated_at, \
                    p.id AS principal_id \
             FROM apps a JOIN principals p ON p.app_id = a.id AND p.kind = 'app' \
             WHERE a.id = $1 AND a.tenant_id = $2",
        )
        .bind(app_id.0)
        .bind(tenant_id.0)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(app_from_row).transpose()
    }

    /// Returns the tenant that owns an app.
    pub async fn app_tenant_id(&self, app_id: AppId) -> Result<Option<TenantId>, StoreError> {
        let tenant_id: Option<Uuid> =
            sqlx::query_scalar("SELECT tenant_id FROM apps WHERE id = $1")
                .bind(app_id.0)
                .fetch_optional(&self.pool)
                .await?;
        Ok(tenant_id.map(TenantId))
    }

    /// Returns the tenant that owns an API key's principal.
    pub async fn api_key_tenant_id(
        &self,
        key_id: ApiKeyId,
    ) -> Result<Option<TenantId>, StoreError> {
        let tenant_id: Option<Uuid> = sqlx::query_scalar(
            "SELECT p.tenant_id FROM api_keys k JOIN principals p ON p.id = k.principal_id \
             WHERE k.id = $1",
        )
        .bind(key_id.0)
        .fetch_optional(&self.pool)
        .await?;
        Ok(tenant_id.map(TenantId))
    }

    /// Lists a tenant's apps newest first using the previous page's last id as cursor.
    pub async fn list_tenant_apps(
        &self,
        tenant_id: TenantId,
        limit: i64,
        cursor: Option<AppId>,
    ) -> Result<Vec<TenantAppRecord>, StoreError> {
        let limit = limit.clamp(1, 100);
        let rows = if let Some(cursor) = cursor {
            sqlx::query(
                "SELECT a.id, a.tenant_id, a.name, a.version, \
                        a.created_at::text AS created_at, a.updated_at::text AS updated_at, \
                        p.id AS principal_id \
                 FROM apps a JOIN principals p ON p.app_id = a.id AND p.kind = 'app' \
                 WHERE a.tenant_id = $3 \
                   AND (a.created_at, a.id) < \
                       (SELECT created_at, id FROM apps \
                        WHERE id = $2 AND tenant_id = $3) \
                 ORDER BY a.created_at DESC, a.id DESC LIMIT $1",
            )
            .bind(limit)
            .bind(cursor.0)
            .bind(tenant_id.0)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query(
                "SELECT a.id, a.tenant_id, a.name, a.version, \
                        a.created_at::text AS created_at, a.updated_at::text AS updated_at, \
                        p.id AS principal_id \
                 FROM apps a JOIN principals p ON p.app_id = a.id AND p.kind = 'app' \
                 WHERE a.tenant_id = $2 \
                 ORDER BY a.created_at DESC, a.id DESC LIMIT $1",
            )
            .bind(limit)
            .bind(tenant_id.0)
            .fetch_all(&self.pool)
            .await?
        };
        rows.iter().map(app_from_row).collect()
    }

    /// Conditionally renames an app when its version matches `expected_version`.
    pub async fn update_tenant_app(
        &self,
        tenant_id: TenantId,
        app_id: AppId,
        name: &str,
        expected_version: i64,
    ) -> Result<TenantAppRecord, StoreError> {
        validate_app_name(name)?;
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "UPDATE apps SET name = $3, version = version + 1, updated_at = now() \
             WHERE id = $1 AND tenant_id = $2 AND version = $4 \
             RETURNING id, tenant_id, name, version, \
                       created_at::text AS created_at, updated_at::text AS updated_at",
        )
        .bind(app_id.0)
        .bind(tenant_id.0)
        .bind(name)
        .bind(expected_version)
        .fetch_optional(&mut *tx)
        .await;
        let row = match row {
            Ok(Some(row)) => row,
            Ok(None) => {
                let current: Option<i64> =
                    sqlx::query_scalar("SELECT version FROM apps WHERE id = $1 AND tenant_id = $2")
                        .bind(app_id.0)
                        .bind(tenant_id.0)
                        .fetch_optional(&mut *tx)
                        .await?;
                return match current {
                    Some(version) => Err(StoreError::Conflict(format!(
                        "app version conflict: expected {expected_version}, current version is {version}"
                    ))),
                    None => Err(StoreError::NotFound("app not found".into())),
                };
            }
            Err(error) if unique_violation(&error) => {
                return Err(StoreError::Conflict(
                    "an app with this name already exists in the tenant".into(),
                ));
            }
            Err(error) => return Err(error.into()),
        };
        let principal_id = app_principal_id(&mut tx, app_id).await?;
        tx.commit().await?;
        Ok(TenantAppRecord {
            id: AppId(row.try_get("id")?),
            tenant_id: TenantId(row.try_get("tenant_id")?),
            name: row.try_get("name")?,
            principal_id,
            version: row.try_get("version")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }

    /// Counts everything an app deletion would remove.
    pub async fn app_deletion_impact(
        &self,
        tenant_id: TenantId,
        app_id: AppId,
    ) -> Result<Option<AppDeletionImpact>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let exists: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM apps WHERE id = $1 AND tenant_id = $2")
                .bind(app_id.0)
                .bind(tenant_id.0)
                .fetch_optional(&mut *tx)
                .await?;
        if exists.is_none() {
            return Ok(None);
        }
        let impact = app_deletion_impact_tx(&mut tx, tenant_id, app_id).await?;
        tx.commit().await?;
        Ok(Some(impact))
    }

    /// Locks an app for deletion and returns storage objects that must be removed first.
    pub async fn begin_app_deletion(
        &self,
        tenant_id: TenantId,
        app_id: AppId,
    ) -> Result<Option<TenantDeletionPlan>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let existing: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM apps WHERE id = $1 AND tenant_id = $2 FOR UPDATE")
                .bind(app_id.0)
                .bind(tenant_id.0)
                .fetch_optional(&mut *tx)
                .await?;
        if existing.is_none() {
            return Ok(None);
        }
        let plan = app_deletion_plan_tx(&mut tx, tenant_id, app_id).await?;
        tx.commit().await?;
        Ok(Some(plan))
    }

    /// Deletes app rows after storage objects have been removed.
    pub async fn finish_app_deletion(
        &self,
        tenant_id: TenantId,
        app_id: AppId,
        expected_keys: &std::collections::BTreeSet<(String, String)>,
    ) -> Result<AppDeletionImpact, StoreError> {
        let mut tx = self.pool.begin().await?;
        let existing: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM apps WHERE id = $1 AND tenant_id = $2 FOR UPDATE")
                .bind(app_id.0)
                .bind(tenant_id.0)
                .fetch_optional(&mut *tx)
                .await?;
        if existing.is_none() {
            return Err(StoreError::NotFound("app not found".into()));
        }
        let plan = app_deletion_plan_tx(&mut tx, tenant_id, app_id).await?;
        if &plan.keys() != expected_keys {
            return Err(StoreError::Conflict(
                "app content changed during deletion; retry".into(),
            ));
        }
        let impact = app_deletion_impact_tx(&mut tx, tenant_id, app_id).await?;
        let app_scope = app_id.to_string();
        for statement in [
            "DELETE FROM live_tickets WHERE tenant_id = $2 AND app_id = $1",
            "DELETE FROM resource_grants WHERE tenant_id = $2 AND app_id = $1",
            "DELETE FROM webhook_events WHERE tenant_id = $2 AND app_id = $1",
            "DELETE FROM webhook_endpoints WHERE tenant_id = $2 AND app_id = $1",
            "DELETE FROM idempotency_records WHERE tenant_id = $2 AND app_id = $1",
            "DELETE FROM processing_stage_results WHERE tenant_id = $2 AND app_id = $1",
            "DELETE FROM transcripts WHERE tenant_id = $2 AND app_id = $1",
            "DELETE FROM session_jobs WHERE tenant_id = $2 AND app_id = $1",
            "DELETE FROM correction_windows WHERE tenant_id = $2 AND app_id = $1",
            "DELETE FROM recording_events WHERE tenant_id = $2 AND app_id = $1",
            "DELETE FROM recordings WHERE tenant_id = $2 AND app_id = $1",
            "DELETE FROM conversation_turns WHERE tenant_id = $2 AND app_id = $1",
            "DELETE FROM conversations WHERE tenant_id = $2 AND app_id = $1",
            "DELETE FROM tts_requests WHERE tenant_id = $2 AND app_id = $1",
            "DELETE FROM session_drafts WHERE tenant_id = $2 AND app_id = $1",
            "DELETE FROM session_chunks WHERE tenant_id = $2 AND app_id = $1",
            "DELETE FROM jobs WHERE tenant_id = $2 AND app_id = $1",
            "DELETE FROM sessions WHERE tenant_id = $2 AND app_id = $1",
            "DELETE FROM speakers WHERE tenant_id = $2 AND app_id = $1",
            "DELETE FROM audio_objects WHERE tenant_id = $2 AND app_id = $1",
            "DELETE FROM oauth_clients WHERE tenant_id = $2 AND app_id = $1",
            "DELETE FROM api_keys WHERE principal_id IN \
                 (SELECT id FROM principals WHERE tenant_id = $2 AND app_id = $1)",
            "DELETE FROM oidc_identities WHERE principal_id IN \
                 (SELECT id FROM principals WHERE tenant_id = $2 AND app_id = $1)",
            "DELETE FROM principals WHERE tenant_id = $2 AND app_id = $1",
        ] {
            sqlx::query(statement)
                .bind(app_id.0)
                .bind(tenant_id.0)
                .execute(&mut *tx)
                .await?;
        }
        for statement in [
            "DELETE FROM quota_policies WHERE tenant_id = $1 \
             AND ((scope_kind = 'app' AND scope_id = $2) \
               OR (scope_kind = 'user' AND scope_id LIKE $2 || ':%'))",
            "DELETE FROM quota_usage WHERE tenant_id = $1 \
             AND ((scope_kind = 'app' AND scope_id = $2) \
               OR (scope_kind = 'user' AND scope_id LIKE $2 || ':%'))",
            "DELETE FROM rate_limit_counters WHERE tenant_id = $1 \
             AND ((scope_kind = 'app' AND scope_id = $2) \
               OR (scope_kind = 'user' AND scope_id LIKE $2 || ':%'))",
        ] {
            sqlx::query(statement)
                .bind(tenant_id.0)
                .bind(&app_scope)
                .execute(&mut *tx)
                .await?;
        }
        // app_destinations and app_speaker_sources use app_id, not scope_id.
        for statement in [
            "DELETE FROM app_destinations WHERE app_id = $1",
            "DELETE FROM app_speaker_sources WHERE app_id = $1",
            "DELETE FROM apps WHERE id = $1 AND tenant_id = $2",
        ] {
            sqlx::query(statement)
                .bind(app_id.0)
                .bind(tenant_id.0)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(impact)
    }

    /// Lists API keys owned by an app newest first.
    pub async fn list_app_api_keys(
        &self,
        app_id: AppId,
        limit: i64,
        cursor: Option<ApiKeyId>,
    ) -> Result<Vec<ApiKeyMetadata>, StoreError> {
        let limit = limit.clamp(1, 100);
        let rows = if let Some(cursor) = cursor {
            sqlx::query(
                "SELECT k.id, k.principal_id, k.role, k.scopes, \
                        k.expires_at::text AS expires_at, k.revoked_at::text AS revoked_at, \
                        k.created_at::text AS created_at, k.last_used_at::text AS last_used_at \
                 FROM api_keys k JOIN principals p ON p.id = k.principal_id \
                 WHERE p.app_id = $3 AND p.kind = 'app' \
                   AND (k.created_at, k.id) < \
                       (SELECT k2.created_at, k2.id FROM api_keys k2 \
                        JOIN principals p2 ON p2.id = k2.principal_id \
                        WHERE k2.id = $2 AND p2.app_id = $3 AND p2.kind = 'app') \
                 ORDER BY k.created_at DESC, k.id DESC LIMIT $1",
            )
            .bind(limit)
            .bind(cursor.0)
            .bind(app_id.0)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query(
                "SELECT k.id, k.principal_id, k.role, k.scopes, \
                        k.expires_at::text AS expires_at, k.revoked_at::text AS revoked_at, \
                        k.created_at::text AS created_at, k.last_used_at::text AS last_used_at \
                 FROM api_keys k JOIN principals p ON p.id = k.principal_id \
                 WHERE p.app_id = $2 AND p.kind = 'app' \
                 ORDER BY k.created_at DESC, k.id DESC LIMIT $1",
            )
            .bind(limit)
            .bind(app_id.0)
            .fetch_all(&self.pool)
            .await?
        };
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

    /// Returns one API key owned by an app.
    pub async fn get_app_api_key(
        &self,
        app_id: AppId,
        key_id: ApiKeyId,
    ) -> Result<Option<ApiKeyMetadata>, StoreError> {
        let row = sqlx::query(
            "SELECT k.id, k.principal_id, k.role, k.scopes, \
                    k.expires_at::text AS expires_at, k.revoked_at::text AS revoked_at, \
                    k.created_at::text AS created_at, k.last_used_at::text AS last_used_at \
             FROM api_keys k JOIN principals p ON p.id = k.principal_id \
             WHERE k.id = $1 AND p.app_id = $2 AND p.kind = 'app'",
        )
        .bind(key_id.0)
        .bind(app_id.0)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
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
        .transpose()
    }

    /// Revokes an API key only when it belongs to the given app.
    pub async fn revoke_app_api_key(
        &self,
        app_id: AppId,
        key_id: ApiKeyId,
    ) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin().await?;
        let principal_id: Option<Uuid> = sqlx::query_scalar(
            "UPDATE api_keys k SET revoked_at = now() \
             FROM principals p \
             WHERE k.id = $1 AND k.principal_id = p.id \
               AND p.app_id = $2 AND p.kind = 'app' \
               AND k.revoked_at IS NULL \
             RETURNING k.principal_id",
        )
        .bind(key_id.0)
        .bind(app_id.0)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(principal_id) = principal_id else {
            return Ok(false);
        };
        sqlx::query("DELETE FROM live_tickets WHERE principal_id = $1 AND grant_id IS NULL")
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

    /// Lists allowed storage destinations for an app in name order.
    pub async fn list_tenant_app_destinations(
        &self,
        app_id: AppId,
        limit: i64,
        cursor: Option<String>,
    ) -> Result<Vec<String>, StoreError> {
        let limit = limit.clamp(1, 100);
        let rows = sqlx::query_scalar(
            "SELECT destination_name FROM app_destinations \
             WHERE app_id = $1 AND ($3::text IS NULL OR destination_name > $3) \
             ORDER BY destination_name LIMIT $2",
        )
        .bind(app_id.0)
        .bind(limit)
        .bind(cursor)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Lists allowed speaker sources for an app in name order.
    pub async fn list_tenant_app_speaker_sources(
        &self,
        app_id: AppId,
        limit: i64,
        cursor: Option<String>,
    ) -> Result<Vec<String>, StoreError> {
        let limit = limit.clamp(1, 100);
        let rows = sqlx::query_scalar(
            "SELECT source_name FROM app_speaker_sources \
             WHERE app_id = $1 AND ($3::text IS NULL OR source_name > $3) \
             ORDER BY source_name LIMIT $2",
        )
        .bind(app_id.0)
        .bind(limit)
        .bind(cursor)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Lists all quota policies for a tenant.
    pub async fn list_quota_policies_for_tenant(
        &self,
        tenant_id: TenantId,
    ) -> Result<Vec<TenantQuotaPolicyRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT scope_kind, scope_id, dimension, limit_value \
             FROM quota_policies WHERE tenant_id = $1 \
             ORDER BY scope_kind, scope_id, dimension",
        )
        .bind(tenant_id.0)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(TenantQuotaPolicyRecord {
                    scope_kind: row.try_get("scope_kind")?,
                    scope_id: row.try_get("scope_id")?,
                    dimension: row.try_get("dimension")?,
                    limit_value: row.try_get("limit_value")?,
                })
            })
            .collect()
    }

    /// Lists current-window quota usage for a tenant.
    pub async fn list_quota_usage_for_tenant(
        &self,
        tenant_id: TenantId,
    ) -> Result<Vec<TenantQuotaUsageRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT scope_kind, scope_id, dimension, window_start::text AS window_start, \
                    used, reserved \
             FROM quota_usage \
             WHERE tenant_id = $1 AND dimension <> 'requests_per_minute' AND window_start = CASE \
                 WHEN dimension LIKE '%\\_month' THEN \
                     date_trunc('month', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' \
                 ELSE to_timestamp(0) END \
             UNION ALL \
             SELECT scope_kind, scope_id, dimension, window_start::text AS window_start, \
                    used, 0::bigint AS reserved \
             FROM rate_limit_counters \
             WHERE tenant_id = $1 AND dimension = 'requests_per_minute' \
               AND window_start = date_trunc('minute', now()) \
             ORDER BY 1, 2, 3",
        )
        .bind(tenant_id.0)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(TenantQuotaUsageRecord {
                    scope_kind: row.try_get("scope_kind")?,
                    scope_id: row.try_get("scope_id")?,
                    dimension: row.try_get("dimension")?,
                    window_start: row.try_get("window_start")?,
                    used: row.try_get("used")?,
                    reserved: row.try_get("reserved")?,
                })
            })
            .collect()
    }

    /// Returns the effective tenant bound for a quota dimension.
    pub async fn quota_bound_for_tenant(
        &self,
        tenant_id: TenantId,
        dimension: &str,
    ) -> Result<Option<i64>, StoreError> {
        let scope_id = tenant_id.to_string();
        let policy: Option<i64> = sqlx::query_scalar(
            "SELECT limit_value FROM quota_policies \
             WHERE tenant_id = $1 AND scope_kind = 'tenant' AND scope_id = $2 \
               AND dimension = $3",
        )
        .bind(tenant_id.0)
        .bind(&scope_id)
        .bind(dimension)
        .fetch_optional(&self.pool)
        .await?;
        if policy.is_some() {
            return Ok(policy);
        }
        let default: Option<i64> = sqlx::query_scalar(
            "SELECT limit_value FROM tenant_default_limits WHERE dimension = $1",
        )
        .bind(dimension)
        .fetch_optional(&self.pool)
        .await?;
        Ok(default)
    }

    /// Conditionally sets an app or user quota policy and returns its previous value.
    pub async fn set_app_quota_limit(
        &self,
        tenant_id: TenantId,
        scope_kind: &str,
        scope_id: &str,
        dimension: &str,
        limit_value: i64,
        expected_limit_value: Option<i64>,
    ) -> Result<Option<i64>, StoreError> {
        if !matches!(scope_kind, "app" | "user") || limit_value < -1 {
            return Err(StoreError::Validation("invalid quota policy".into()));
        }
        let mut tx = self.pool.begin().await?;
        let current: Option<i64> = sqlx::query_scalar(
            "SELECT limit_value FROM quota_policies \
             WHERE tenant_id = $1 AND scope_kind = $2 AND scope_id = $3 \
               AND dimension = $4 FOR UPDATE",
        )
        .bind(tenant_id.0)
        .bind(scope_kind)
        .bind(scope_id)
        .bind(dimension)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(expected) = expected_limit_value {
            match current {
                Some(actual) if actual == expected => {}
                Some(actual) => {
                    return Err(StoreError::Conflict(format!(
                        "quota policy conflict: expected {expected}, current limit is {actual}"
                    )));
                }
                None => {
                    return Err(StoreError::Conflict(
                        "quota policy does not exist for expected_limit_value".into(),
                    ));
                }
            }
        }
        sqlx::query(
            "INSERT INTO quota_policies \
             (tenant_id, scope_kind, scope_id, dimension, limit_value) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (tenant_id, scope_kind, scope_id, dimension) \
             DO UPDATE SET limit_value = EXCLUDED.limit_value",
        )
        .bind(tenant_id.0)
        .bind(scope_kind)
        .bind(scope_id)
        .bind(dimension)
        .bind(limit_value)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(current)
    }

    /// Lists a tenant's management audit history newest first with an id cursor.
    pub async fn list_tenant_audit(
        &self,
        tenant_id: TenantId,
        limit: i64,
        cursor: Option<i64>,
    ) -> Result<Vec<AdminAuditEvent>, StoreError> {
        let limit = limit.clamp(1, 100);
        let rows = sqlx::query(
            "SELECT id, actor_principal_id, action, target_type, target_id, details, \
                    created_at::text AS created_at \
             FROM admin_audit \
             WHERE tenant_id = $1 AND ($3::bigint IS NULL OR id < $3) \
             ORDER BY id DESC LIMIT $2",
        )
        .bind(tenant_id.0)
        .bind(limit)
        .bind(cursor)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(AdminAuditEvent {
                    id: row.try_get("id")?,
                    actor_principal_id: row
                        .try_get::<Option<Uuid>, _>("actor_principal_id")?
                        .map(PrincipalId),
                    action: row.try_get("action")?,
                    target_type: row.try_get("target_type")?,
                    target_id: row.try_get("target_id")?,
                    details: row.try_get("details")?,
                    created_at: row.try_get("created_at")?,
                })
            })
            .collect()
    }
}

async fn app_deletion_plan_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: TenantId,
    app_id: AppId,
) -> Result<TenantDeletionPlan, StoreError> {
    let audio_rows = sqlx::query(
        "SELECT id, destination, object_key, media_type, size_bytes \
         FROM audio_objects \
         WHERE tenant_id = $1 AND app_id = $2 ORDER BY id",
    )
    .bind(tenant_id.0)
    .bind(app_id.0)
    .fetch_all(&mut **tx)
    .await?;
    let mut audio = Vec::with_capacity(audio_rows.len());
    for row in audio_rows {
        audio.push(sap_domain::AudioObject {
            id: sap_domain::AudioObjectId(row.try_get("id")?),
            destination: row.try_get("destination")?,
            object_key: row.try_get("object_key")?,
            media_type: row.try_get("media_type")?,
            size_bytes: row.try_get("size_bytes")?,
        });
    }
    let chunk_keys = sqlx::query(
        "SELECT s.destination, c.object_key \
         FROM session_chunks c JOIN sessions s ON s.id = c.session_id \
         WHERE c.tenant_id = $1 AND c.app_id = $2 \
         ORDER BY s.destination, c.object_key",
    )
    .bind(tenant_id.0)
    .bind(app_id.0)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .map(|row| Ok((row.try_get("destination")?, row.try_get("object_key")?)))
    .collect::<Result<Vec<_>, StoreError>>()?;
    Ok(TenantDeletionPlan { audio, chunk_keys })
}

async fn count_app_rows(
    tx: &mut Transaction<'_, Postgres>,
    query: &'static str,
    tenant_id: TenantId,
    app_id: AppId,
) -> Result<i64, StoreError> {
    let count: i64 = sqlx::query_scalar(query)
        .bind(tenant_id.0)
        .bind(app_id.0)
        .fetch_one(&mut **tx)
        .await?;
    Ok(count)
}

async fn count_app_id_rows(
    tx: &mut Transaction<'_, Postgres>,
    query: &'static str,
    app_id: AppId,
) -> Result<i64, StoreError> {
    let count: i64 = sqlx::query_scalar(query)
        .bind(app_id.0)
        .fetch_one(&mut **tx)
        .await?;
    Ok(count)
}

async fn app_deletion_impact_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: TenantId,
    app_id: AppId,
) -> Result<AppDeletionImpact, StoreError> {
    let app_scope = app_id.to_string();
    let quota_policies: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM quota_policies WHERE tenant_id = $1 \
         AND ((scope_kind = 'app' AND scope_id = $2) \
           OR (scope_kind = 'user' AND scope_id LIKE $2 || ':%'))",
    )
    .bind(tenant_id.0)
    .bind(&app_scope)
    .fetch_one(&mut **tx)
    .await?;
    Ok(AppDeletionImpact {
        audio_objects: count_app_rows(
            tx,
            "SELECT count(*) FROM audio_objects WHERE tenant_id = $1 AND app_id = $2",
            tenant_id,
            app_id,
        )
        .await?,
        session_chunks: count_app_rows(
            tx,
            "SELECT count(*) FROM session_chunks WHERE tenant_id = $1 AND app_id = $2",
            tenant_id,
            app_id,
        )
        .await?,
        recordings: count_app_rows(
            tx,
            "SELECT count(*) FROM recordings WHERE tenant_id = $1 AND app_id = $2",
            tenant_id,
            app_id,
        )
        .await?,
        transcripts: count_app_rows(
            tx,
            "SELECT count(*) FROM transcripts WHERE tenant_id = $1 AND app_id = $2",
            tenant_id,
            app_id,
        )
        .await?,
        sessions: count_app_rows(
            tx,
            "SELECT count(*) FROM sessions WHERE tenant_id = $1 AND app_id = $2",
            tenant_id,
            app_id,
        )
        .await?,
        jobs: count_app_rows(
            tx,
            "SELECT count(*) FROM jobs WHERE tenant_id = $1 AND app_id = $2",
            tenant_id,
            app_id,
        )
        .await?,
        speakers: count_app_rows(
            tx,
            "SELECT count(*) FROM speakers WHERE tenant_id = $1 AND app_id = $2",
            tenant_id,
            app_id,
        )
        .await?,
        conversations: count_app_rows(
            tx,
            "SELECT count(*) FROM conversations WHERE tenant_id = $1 AND app_id = $2",
            tenant_id,
            app_id,
        )
        .await?,
        tts_requests: count_app_rows(
            tx,
            "SELECT count(*) FROM tts_requests WHERE tenant_id = $1 AND app_id = $2",
            tenant_id,
            app_id,
        )
        .await?,
        api_keys: count_app_id_rows(
            tx,
            "SELECT count(*) FROM api_keys k JOIN principals p ON p.id = k.principal_id \
             WHERE p.app_id = $1 AND p.kind = 'app'",
            app_id,
        )
        .await?,
        oauth_clients: count_app_rows(
            tx,
            "SELECT count(*) FROM oauth_clients WHERE tenant_id = $1 AND app_id = $2",
            tenant_id,
            app_id,
        )
        .await?,
        destinations: count_app_id_rows(
            tx,
            "SELECT count(*) FROM app_destinations WHERE app_id = $1",
            app_id,
        )
        .await?,
        speaker_sources: count_app_id_rows(
            tx,
            "SELECT count(*) FROM app_speaker_sources WHERE app_id = $1",
            app_id,
        )
        .await?,
        resource_grants: count_app_rows(
            tx,
            "SELECT count(*) FROM resource_grants WHERE tenant_id = $1 AND app_id = $2",
            tenant_id,
            app_id,
        )
        .await?,
        webhook_endpoints: count_app_rows(
            tx,
            "SELECT count(*) FROM webhook_endpoints WHERE tenant_id = $1 AND app_id = $2",
            tenant_id,
            app_id,
        )
        .await?,
        quota_policies,
    })
}
