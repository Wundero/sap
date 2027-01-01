//! Tenant OAuth registration tokens, RFC 7591 registrations, and RFC 7592 updates.

use sap_domain::{
    AppId, OAuthClientId, OAuthClientRegistrationSource, PrincipalId, TenantId, TenantState,
};
use sqlx::{AssertSqlSafe, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::oauth::{NewOAuthClient, NewOAuthClientKey, OAuthClientRecord, create_oauth_client_tx};
use crate::{Store, StoreError};

/// A tenant-created registration token for one app.
#[derive(Debug, Clone)]
pub struct OAuthRegistrationTokenRecord {
    /// Token identifier.
    pub id: Uuid,
    /// Owning tenant.
    pub tenant_id: TenantId,
    /// Owning app.
    pub app_id: AppId,
    /// Display name.
    pub name: String,
    /// Scopes clients created with the token may request.
    pub allowed_scopes: Vec<String>,
    /// Client types clients created with the token may use.
    pub allowed_client_types: Vec<String>,
    /// Expiry timestamp.
    pub expires_at: String,
    /// Maximum successful registrations.
    pub max_uses: i64,
    /// Successful registrations so far.
    pub uses_count: i64,
    /// Principal that created the token.
    pub created_by_principal_id: Option<PrincipalId>,
    /// Creation timestamp.
    pub created_at: String,
    /// Last successful use timestamp.
    pub last_used_at: Option<String>,
    /// Revocation timestamp.
    pub revoked_at: Option<String>,
    /// Whether the token has expired.
    pub expired: bool,
}

/// Inputs for creating a registration token.
#[derive(Debug, Clone)]
pub struct NewOAuthRegistrationToken {
    /// Token identifier.
    pub id: Uuid,
    /// Owning tenant.
    pub tenant_id: TenantId,
    /// Owning app.
    pub app_id: AppId,
    /// Display name.
    pub name: String,
    /// SHA-256 hash of the one-time token value.
    pub token_hash: Vec<u8>,
    /// Allowed app scopes.
    pub allowed_scopes: Vec<String>,
    /// Allowed client types.
    pub allowed_client_types: Vec<String>,
    /// Expiry timestamp (RFC 3339 or Postgres timestamp string).
    pub expires_at: String,
    /// Maximum successful registrations.
    pub max_uses: i64,
    /// Creating principal.
    pub created_by: PrincipalId,
}

/// Deployment limits for dynamic registration.
#[derive(Debug, Clone, Copy)]
pub struct RegistrationLimits {
    /// Maximum active OAuth clients per app.
    pub max_clients_per_app: i64,
    /// Maximum RFC 7591 registrations per app per minute.
    pub registrations_per_minute: i64,
}

/// Replacement metadata for an RFC 7592 client update.
#[derive(Debug, Clone)]
pub struct OAuthClientUpdate {
    /// Display name.
    pub name: String,
    /// Allowed app scopes.
    pub allowed_scopes: Vec<String>,
    /// Allowed signing/token algorithms.
    pub allowed_algorithms: Vec<String>,
    /// Optional JWKS URL.
    pub jwks_url: Option<String>,
    /// Optional workload issuer.
    pub workload_issuer: Option<String>,
    /// Optional workload audience.
    pub workload_audience: Option<String>,
    /// Workload subject patterns.
    pub workload_subject_patterns: Vec<String>,
    /// Exact IAM role ARN for an `aws_role` client.
    pub aws_role_arn: Option<String>,
    /// Replacement signing keys for a `private_key_jwt` client.
    pub keys: Vec<NewOAuthClientKey>,
}

const REGISTRATION_TOKEN_COLUMNS: &str = "id, tenant_id, app_id, name, allowed_scopes, \
    allowed_client_types, expires_at::text AS expires_at, max_uses, uses_count, \
    created_by_principal_id, created_at::text AS created_at, \
    last_used_at::text AS last_used_at, revoked_at::text AS revoked_at, \
    (expires_at <= now()) AS expired";

fn registration_token_from_row(
    row: &sqlx::postgres::PgRow,
) -> Result<OAuthRegistrationTokenRecord, StoreError> {
    Ok(OAuthRegistrationTokenRecord {
        id: row.try_get("id")?,
        tenant_id: TenantId(row.try_get("tenant_id")?),
        app_id: AppId(row.try_get("app_id")?),
        name: row.try_get("name")?,
        allowed_scopes: row.try_get("allowed_scopes")?,
        allowed_client_types: row.try_get("allowed_client_types")?,
        expires_at: row.try_get("expires_at")?,
        max_uses: row.try_get("max_uses")?,
        uses_count: row.try_get("uses_count")?,
        created_by_principal_id: row
            .try_get::<Option<Uuid>, _>("created_by_principal_id")?
            .map(PrincipalId),
        created_at: row.try_get("created_at")?,
        last_used_at: row.try_get("last_used_at")?,
        revoked_at: row.try_get("revoked_at")?,
        expired: row.try_get("expired")?,
    })
}

async fn insert_registration_token_tx(
    tx: &mut Transaction<'_, Postgres>,
    token: &NewOAuthRegistrationToken,
) -> Result<OAuthRegistrationTokenRecord, StoreError> {
    let row = sqlx::query("SELECT state FROM tenants WHERE id = $1 FOR SHARE")
        .bind(token.tenant_id.0)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(|| StoreError::NotFound("tenant not found".into()))?;
    let state: String = row.try_get("state")?;
    if state == TenantState::Deleting.as_str() {
        return Err(StoreError::Conflict(
            "cannot create a registration token for a deleting tenant".into(),
        ));
    }
    sqlx::query(
        "INSERT INTO oauth_registration_tokens \
         (id, tenant_id, app_id, name, token_hash, allowed_scopes, \
          allowed_client_types, expires_at, max_uses, created_by_principal_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8::timestamptz, $9, $10)",
    )
    .bind(token.id)
    .bind(token.tenant_id.0)
    .bind(token.app_id.0)
    .bind(&token.name)
    .bind(&token.token_hash)
    .bind(&token.allowed_scopes)
    .bind(&token.allowed_client_types)
    .bind(&token.expires_at)
    .bind(token.max_uses)
    .bind(token.created_by.0)
    .execute(&mut **tx)
    .await?;
    let row = sqlx::query(AssertSqlSafe(format!(
        "SELECT {REGISTRATION_TOKEN_COLUMNS} FROM oauth_registration_tokens WHERE id = $1"
    )))
    .bind(token.id)
    .fetch_one(&mut **tx)
    .await?;
    registration_token_from_row(&row)
}

impl Store {
    /// Creates a registration token for a tenant-owned app.
    pub async fn create_oauth_registration_token(
        &self,
        token: &NewOAuthRegistrationToken,
    ) -> Result<OAuthRegistrationTokenRecord, StoreError> {
        let mut tx = self.pool.begin().await?;
        let app: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM apps WHERE id = $1 AND tenant_id = $2 FOR SHARE")
                .bind(token.app_id.0)
                .bind(token.tenant_id.0)
                .fetch_optional(&mut *tx)
                .await?;
        if app.is_none() {
            return Err(StoreError::NotFound("app not found".into()));
        }
        let record = insert_registration_token_tx(&mut tx, token).await?;
        tx.commit().await?;
        Ok(record)
    }

    /// Lists registration tokens for one app newest first with an id cursor.
    pub async fn list_oauth_registration_tokens_page(
        &self,
        tenant_id: TenantId,
        app_id: AppId,
        limit: i64,
        cursor: Option<Uuid>,
    ) -> Result<Vec<OAuthRegistrationTokenRecord>, StoreError> {
        let limit = limit.clamp(1, 100);
        let rows = if let Some(cursor) = cursor {
            sqlx::query(AssertSqlSafe(format!(
                "SELECT {REGISTRATION_TOKEN_COLUMNS} FROM oauth_registration_tokens \
                 WHERE tenant_id = $3 AND app_id = $4 \
                   AND (created_at, id) < \
                       (SELECT created_at, id FROM oauth_registration_tokens \
                        WHERE id = $2 AND tenant_id = $3 AND app_id = $4) \
                 ORDER BY created_at DESC, id DESC LIMIT $1"
            )))
            .bind(limit)
            .bind(cursor)
            .bind(tenant_id.0)
            .bind(app_id.0)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query(AssertSqlSafe(format!(
                "SELECT {REGISTRATION_TOKEN_COLUMNS} FROM oauth_registration_tokens \
                 WHERE tenant_id = $2 AND app_id = $3 \
                 ORDER BY created_at DESC, id DESC LIMIT $1"
            )))
            .bind(limit)
            .bind(tenant_id.0)
            .bind(app_id.0)
            .fetch_all(&self.pool)
            .await?
        };
        rows.iter().map(registration_token_from_row).collect()
    }

    /// Returns one registration token scoped to a tenant app.
    pub async fn get_oauth_registration_token(
        &self,
        tenant_id: TenantId,
        app_id: AppId,
        id: Uuid,
    ) -> Result<Option<OAuthRegistrationTokenRecord>, StoreError> {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT {REGISTRATION_TOKEN_COLUMNS} FROM oauth_registration_tokens \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3"
        )))
        .bind(id)
        .bind(tenant_id.0)
        .bind(app_id.0)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(registration_token_from_row).transpose()
    }

    /// Returns a registration token for internal bound checks.
    pub async fn get_oauth_registration_token_by_id(
        &self,
        id: Uuid,
    ) -> Result<Option<OAuthRegistrationTokenRecord>, StoreError> {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT {REGISTRATION_TOKEN_COLUMNS} FROM oauth_registration_tokens WHERE id = $1"
        )))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(registration_token_from_row).transpose()
    }

    /// Looks up a registration token by its hashed bearer value.
    pub async fn oauth_registration_token_by_hash(
        &self,
        token_hash: &[u8],
    ) -> Result<Option<OAuthRegistrationTokenRecord>, StoreError> {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT {REGISTRATION_TOKEN_COLUMNS} FROM oauth_registration_tokens \
             WHERE token_hash = $1"
        )))
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(registration_token_from_row).transpose()
    }

    /// Revokes a registration token, optionally revoking clients it created.
    ///
    /// Returns `None` when the token does not belong to the tenant app, otherwise
    /// the number of newly revoked clients.
    pub async fn revoke_oauth_registration_token(
        &self,
        tenant_id: TenantId,
        app_id: AppId,
        id: Uuid,
        revoke_clients: bool,
    ) -> Result<Option<u64>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let existing: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM oauth_registration_tokens \
             WHERE id = $1 AND tenant_id = $2 AND app_id = $3 FOR UPDATE",
        )
        .bind(id)
        .bind(tenant_id.0)
        .bind(app_id.0)
        .fetch_optional(&mut *tx)
        .await?;
        if existing.is_none() {
            return Ok(None);
        }
        sqlx::query(
            "UPDATE oauth_registration_tokens SET revoked_at = COALESCE(revoked_at, now()) \
             WHERE id = $1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        let mut revoked_clients = 0u64;
        if revoke_clients {
            for statement in [
                "UPDATE oauth_client_secrets SET revoked_at = now() \
                 WHERE revoked_at IS NULL AND client_id IN \
                   (SELECT id FROM oauth_clients WHERE registration_token_id = $1)",
                "UPDATE oauth_client_keys SET revoked_at = now() \
                 WHERE revoked_at IS NULL AND client_id IN \
                   (SELECT id FROM oauth_clients WHERE registration_token_id = $1)",
                "UPDATE oauth_tokens SET revoked_at = now() \
                 WHERE revoked_at IS NULL AND client_id IN \
                   (SELECT id FROM oauth_clients WHERE registration_token_id = $1)",
            ] {
                sqlx::query(statement).bind(id).execute(&mut *tx).await?;
            }
            let revoked: Vec<Uuid> = sqlx::query_scalar(
                "UPDATE oauth_clients SET revoked_at = now() \
                 WHERE registration_token_id = $1 AND revoked_at IS NULL RETURNING id",
            )
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
            revoked_clients = u64::try_from(revoked.len()).unwrap_or(u64::MAX);
        }
        tx.commit().await?;
        Ok(Some(revoked_clients))
    }

    /// Registers an RFC 7591 client while consuming one use of its registration token.
    #[allow(clippy::too_many_arguments)]
    pub async fn register_oauth_client_with_token(
        &self,
        token_hash: &[u8],
        client: &NewOAuthClient,
        secret: Option<(Uuid, &[u8])>,
        keys: &[NewOAuthClientKey],
        limits: RegistrationLimits,
    ) -> Result<OAuthClientRecord, StoreError> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT {REGISTRATION_TOKEN_COLUMNS} FROM oauth_registration_tokens \
             WHERE token_hash = $1 FOR UPDATE"
        )))
        .bind(token_hash)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| StoreError::NotFound("registration token not found".into()))?;
        let token = registration_token_from_row(&row)?;
        if token.revoked_at.is_some() || token.expired || token.uses_count >= token.max_uses {
            return Err(StoreError::Forbidden(
                "registration token is expired, revoked, or exhausted".into(),
            ));
        }
        if token.app_id != client.app_id
            || client.registration_token_id != Some(token.id)
            || client.registration_source != OAuthClientRegistrationSource::Rfc7591
        {
            return Err(StoreError::Validation(
                "registration does not match its registration token".into(),
            ));
        }
        let app_row = sqlx::query(
            "SELECT a.tenant_id, t.state FROM apps a JOIN tenants t ON t.id = a.tenant_id \
             WHERE a.id = $1 FOR UPDATE OF a FOR SHARE OF t",
        )
        .bind(token.app_id.0)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| StoreError::NotFound("app not found".into()))?;
        let tenant_id: Uuid = app_row.try_get("tenant_id")?;
        let state: String = app_row.try_get("state")?;
        if tenant_id != token.tenant_id.0 || state != TenantState::Active.as_str() {
            return Err(StoreError::Forbidden(
                "tenant is not active for dynamic registration".into(),
            ));
        }
        if !client
            .allowed_scopes
            .iter()
            .all(|scope| token.allowed_scopes.contains(scope))
            || !token
                .allowed_client_types
                .contains(&client.client_type.as_str().to_owned())
        {
            return Err(StoreError::Forbidden(
                "client exceeds registration token bounds".into(),
            ));
        }
        let active_clients: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM oauth_clients \
             WHERE app_id = $1 AND revoked_at IS NULL \
               AND (expires_at IS NULL OR expires_at > now())",
        )
        .bind(token.app_id.0)
        .fetch_one(&mut *tx)
        .await?;
        if active_clients >= limits.max_clients_per_app {
            return Err(StoreError::QuotaExceeded {
                dimension: "oauth_clients_per_app".into(),
                retry_at: None,
                hard: false,
            });
        }
        let recent_registrations: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM oauth_clients \
             WHERE app_id = $1 AND registration_source = 'rfc7591' \
               AND created_at > now() - interval '1 minute'",
        )
        .bind(token.app_id.0)
        .fetch_one(&mut *tx)
        .await?;
        if recent_registrations >= limits.registrations_per_minute {
            return Err(StoreError::QuotaExceeded {
                dimension: "oauth_registrations_per_minute".into(),
                retry_at: None,
                hard: false,
            });
        }
        let record = create_oauth_client_tx(&mut tx, client, secret, keys).await?;
        sqlx::query(
            "UPDATE oauth_registration_tokens \
             SET uses_count = uses_count + 1, last_used_at = now() WHERE id = $1",
        )
        .bind(token.id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(record)
    }

    /// Updates an RFC 7591 client's metadata while enforcing its registration token bounds.
    pub async fn update_registered_oauth_client(
        &self,
        client_id: OAuthClientId,
        update: &OAuthClientUpdate,
    ) -> Result<Option<OAuthClientRecord>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT client_type, registration_token_id, revoked_at IS NOT NULL AS revoked \
             FROM oauth_clients WHERE id = $1 FOR UPDATE",
        )
        .bind(client_id.0)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let client_type: String = row.try_get("client_type")?;
        if row.try_get::<bool, _>("revoked")? {
            return Err(StoreError::Conflict("oauth client is revoked".into()));
        }
        let registration_token_id: Option<Uuid> = row.try_get("registration_token_id")?;
        if let Some(token_id) = registration_token_id {
            let token_row = sqlx::query(
                "SELECT allowed_scopes, allowed_client_types FROM oauth_registration_tokens \
                 WHERE id = $1",
            )
            .bind(token_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| StoreError::InvalidData("registration token is missing".into()))?;
            let allowed_scopes: Vec<String> = token_row.try_get("allowed_scopes")?;
            let allowed_types: Vec<String> = token_row.try_get("allowed_client_types")?;
            if !update
                .allowed_scopes
                .iter()
                .all(|scope| allowed_scopes.contains(scope))
                || !allowed_types.contains(&client_type)
            {
                return Err(StoreError::Forbidden(
                    "client exceeds registration token bounds".into(),
                ));
            }
        }
        sqlx::query(
            "UPDATE oauth_clients SET name = $2, allowed_scopes = $3, \
                    allowed_algorithms = $4, jwks_url = $5, workload_issuer = $6, \
                    workload_audience = $7, workload_subject_patterns = $8, \
                    aws_role_arn = $9 \
             WHERE id = $1",
        )
        .bind(client_id.0)
        .bind(&update.name)
        .bind(&update.allowed_scopes)
        .bind(&update.allowed_algorithms)
        .bind(&update.jwks_url)
        .bind(&update.workload_issuer)
        .bind(&update.workload_audience)
        .bind(&update.workload_subject_patterns)
        .bind(&update.aws_role_arn)
        .execute(&mut *tx)
        .await?;
        if client_type == "private_key_jwt" {
            sqlx::query(
                "UPDATE oauth_client_keys SET revoked_at = now(), \
                        expires_at = LEAST(COALESCE(expires_at, now()), now()) \
                 WHERE client_id = $1 AND revoked_at IS NULL",
            )
            .bind(client_id.0)
            .execute(&mut *tx)
            .await?;
            for key in &update.keys {
                sqlx::query(
                    "INSERT INTO oauth_client_keys (id, client_id, kid, alg, jwk) \
                     VALUES ($1, $2, $3, $4, $5)",
                )
                .bind(key.id)
                .bind(client_id.0)
                .bind(&key.kid)
                .bind(&key.alg)
                .bind(&key.jwk)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        self.get_oauth_client(client_id).await
    }

    /// Returns a client when the bearer value matches its RFC 7592 access token.
    pub async fn oauth_client_by_registration_access_token(
        &self,
        client_id: OAuthClientId,
        token_hash: &[u8],
    ) -> Result<Option<OAuthClientRecord>, StoreError> {
        let matches: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM oauth_clients \
             WHERE id = $1 AND registration_access_token_hash = $2)",
        )
        .bind(client_id.0)
        .bind(token_hash)
        .fetch_one(&self.pool)
        .await?;
        if !matches {
            return Ok(None);
        }
        self.get_oauth_client(client_id).await
    }
}
