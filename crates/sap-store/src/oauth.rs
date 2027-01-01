//! OAuth client-credentials client, credential, token, and replay persistence.

use sap_domain::{
    AppId, OAuthClientId, OAuthClientKind, OAuthClientRegistrationSource, PrincipalId, TenantId,
    TenantState,
};
use sqlx::Row;
use uuid::Uuid;

use crate::{Store, StoreError};

/// A registered OAuth client and its non-secret configuration.
#[derive(Debug, Clone)]
pub struct OAuthClientRecord {
    /// Client identifier.
    pub id: OAuthClientId,
    /// Owning tenant.
    pub tenant_id: TenantId,
    /// Owning app.
    pub app_id: AppId,
    /// Display name.
    pub name: String,
    /// Authentication kind.
    pub client_type: OAuthClientKind,
    /// Scopes the client may request.
    pub allowed_scopes: Vec<String>,
    /// Asymmetric algorithms accepted for assertions or workload tokens.
    pub allowed_algorithms: Vec<String>,
    /// JWKS URL for a signing-key client or workload issuer.
    pub jwks_url: Option<String>,
    /// Exact workload token issuer.
    pub workload_issuer: Option<String>,
    /// Exact workload token audience.
    pub workload_audience: Option<String>,
    /// Workload subject patterns.
    pub workload_subject_patterns: Vec<String>,
    /// Exact IAM role ARN for an `aws_role` client.
    pub aws_role_arn: Option<String>,
    /// Creation timestamp.
    pub created_at: String,
    /// Revocation timestamp.
    pub revoked_at: Option<String>,
    /// Expiry timestamp for dynamically registered clients.
    pub expires_at: Option<String>,
    /// Last time the client authenticated or issued a token.
    pub last_used_at: Option<String>,
    /// Whether the dynamic client expiry has passed.
    pub expired: bool,
    /// How the client was registered.
    pub registration_source: OAuthClientRegistrationSource,
    /// Registration token that allowed this dynamic client, when applicable.
    pub registration_token_id: Option<uuid::Uuid>,
    /// External client identifier for client ID metadata document clients.
    pub external_client_id: Option<String>,
    /// Registered public signing keys and expiry metadata.
    pub keys: Vec<OAuthClientKeyRecord>,
}

/// Public metadata for one registered signing key.
#[derive(Debug, Clone)]
pub struct OAuthClientKeyRecord {
    /// Key row identifier.
    pub id: Uuid,
    /// Key identifier used in JWT headers.
    pub kid: String,
    /// Signing algorithm.
    pub alg: String,
    /// Public JWK document.
    pub jwk: serde_json::Value,
    /// Optional expiry for rotation overlap.
    pub expires_at: Option<String>,
    /// Revocation timestamp.
    pub revoked_at: Option<String>,
    /// Creation timestamp.
    pub created_at: String,
}

/// Inputs for registering a new OAuth client.
#[derive(Debug, Clone)]
pub struct NewOAuthClient {
    /// Client identifier.
    pub id: OAuthClientId,
    /// Owning app; the tenant is derived from the app.
    pub app_id: AppId,
    /// Display name.
    pub name: String,
    /// Authentication kind.
    pub client_type: OAuthClientKind,
    /// Allowed scopes.
    pub allowed_scopes: Vec<String>,
    /// Allowed algorithms.
    pub allowed_algorithms: Vec<String>,
    /// Optional JWKS URL.
    pub jwks_url: Option<String>,
    /// Optional workload issuer.
    pub workload_issuer: Option<String>,
    /// Optional workload audience.
    pub workload_audience: Option<String>,
    /// Optional workload subject patterns.
    pub workload_subject_patterns: Vec<String>,
    /// Exact IAM role ARN for an `aws_role` client.
    pub aws_role_arn: Option<String>,
    /// How the client is being registered.
    pub registration_source: OAuthClientRegistrationSource,
    /// Registration token that allowed this client.
    pub registration_token_id: Option<uuid::Uuid>,
    /// Hash of the RFC 7592 registration access token.
    pub registration_access_token_hash: Option<Vec<u8>>,
    /// External client identifier for metadata document clients.
    pub external_client_id: Option<String>,
    /// Optional expiry timestamp for dynamic clients.
    pub expires_at: Option<String>,
}

/// A new public key row for a signing-key client.
#[derive(Debug, Clone)]
pub struct NewOAuthClientKey {
    /// Key row identifier.
    pub id: Uuid,
    /// Key identifier used in JWT headers.
    pub kid: String,
    /// Signing algorithm.
    pub alg: String,
    /// Public JWK document.
    pub jwk: serde_json::Value,
}

/// Client state and tenant state used during token endpoint authentication.
#[derive(Debug, Clone)]
pub struct OAuthClientAuthRecord {
    /// Client configuration.
    pub client: OAuthClientRecord,
    /// Current tenant lifecycle state.
    pub tenant_state: TenantState,
}

/// An OAuth token resolved to its app principal and scopes.
#[derive(Debug, Clone)]
pub struct OAuthTokenPrincipal {
    /// Client that issued the token.
    pub client_id: OAuthClientId,
    /// App principal that owns the client.
    pub principal_id: PrincipalId,
    /// Owning tenant.
    pub tenant_id: TenantId,
    /// Owning app.
    pub app_id: AppId,
    /// Issued scopes.
    pub scopes: Vec<String>,
    /// Current lifecycle state of the token's tenant.
    pub tenant_state: TenantState,
}

fn parse_tenant_state(value: Option<String>) -> Result<Option<TenantState>, StoreError> {
    value
        .map(|state| {
            TenantState::parse(&state)
                .ok_or_else(|| StoreError::InvalidData(format!("invalid tenant state '{state}'")))
        })
        .transpose()
}

fn client_from_row(row: &sqlx::postgres::PgRow) -> Result<OAuthClientRecord, StoreError> {
    let kind_raw: String = row.try_get("client_type")?;
    let client_type = OAuthClientKind::parse(&kind_raw).ok_or_else(|| {
        StoreError::InvalidData(format!("invalid oauth client type '{kind_raw}'"))
    })?;
    let source_raw: String = row.try_get("registration_source")?;
    let registration_source =
        OAuthClientRegistrationSource::parse(&source_raw).ok_or_else(|| {
            StoreError::InvalidData(format!("invalid oauth registration source '{source_raw}'"))
        })?;
    Ok(OAuthClientRecord {
        id: OAuthClientId(row.try_get("id")?),
        tenant_id: TenantId(row.try_get("tenant_id")?),
        app_id: AppId(row.try_get("app_id")?),
        name: row.try_get("name")?,
        client_type,
        allowed_scopes: row.try_get("allowed_scopes")?,
        allowed_algorithms: row.try_get("allowed_algorithms")?,
        jwks_url: row.try_get("jwks_url")?,
        workload_issuer: row.try_get("workload_issuer")?,
        workload_audience: row.try_get("workload_audience")?,
        workload_subject_patterns: row.try_get("workload_subject_patterns")?,
        aws_role_arn: row.try_get("aws_role_arn")?,
        created_at: row.try_get("created_at")?,
        revoked_at: row.try_get("revoked_at")?,
        expires_at: row.try_get("expires_at")?,
        last_used_at: row.try_get("last_used_at")?,
        expired: row.try_get("expired")?,
        registration_source,
        registration_token_id: row.try_get("registration_token_id")?,
        external_client_id: row.try_get("external_client_id")?,
        keys: Vec::new(),
    })
}

/// Registers an OAuth client, optional initial secret, and optional initial keys
/// inside an existing transaction.
pub async fn create_oauth_client_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    client: &NewOAuthClient,
    secret: Option<(Uuid, &[u8])>,
    keys: &[NewOAuthClientKey],
) -> Result<OAuthClientRecord, StoreError> {
    let row = sqlx::query(
        "SELECT a.tenant_id, t.state \
         FROM apps a JOIN tenants t ON t.id = a.tenant_id \
         WHERE a.id = $1 FOR SHARE OF t",
    )
    .bind(client.app_id.0)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Err(StoreError::NotFound("app not found".into()));
    };
    let tenant_id: Uuid = row.try_get("tenant_id")?;
    let state: String = row.try_get("state")?;
    if state == TenantState::Deleting.as_str() {
        return Err(StoreError::Conflict(
            "cannot create an OAuth client for a deleting tenant".into(),
        ));
    }
    sqlx::query(
        "INSERT INTO oauth_clients \
         (id, tenant_id, app_id, name, client_type, allowed_scopes, \
          allowed_algorithms, jwks_url, workload_issuer, workload_audience, \
          workload_subject_patterns, aws_role_arn, registration_source, \
          registration_token_id, registration_access_token_hash, external_client_id, \
          expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, \
                 $16, $17::timestamptz)",
    )
    .bind(client.id.0)
    .bind(tenant_id)
    .bind(client.app_id.0)
    .bind(&client.name)
    .bind(client.client_type.as_str())
    .bind(&client.allowed_scopes)
    .bind(&client.allowed_algorithms)
    .bind(&client.jwks_url)
    .bind(&client.workload_issuer)
    .bind(&client.workload_audience)
    .bind(&client.workload_subject_patterns)
    .bind(&client.aws_role_arn)
    .bind(client.registration_source.as_str())
    .bind(client.registration_token_id)
    .bind(&client.registration_access_token_hash)
    .bind(&client.external_client_id)
    .bind(&client.expires_at)
    .execute(&mut **tx)
    .await
    .map_err(|error| {
        crate::map_constraint_error(
            error,
            "OAuth client identifier, external client URL, or AWS role ARN already exists",
        )
    })?;
    if let Some((secret_id, secret_hash)) = secret {
        sqlx::query(
            "INSERT INTO oauth_client_secrets (id, client_id, secret_hash) \
             VALUES ($1, $2, $3)",
        )
        .bind(secret_id)
        .bind(client.id.0)
        .bind(secret_hash)
        .execute(&mut **tx)
        .await?;
    }
    for key in keys {
        sqlx::query(
            "INSERT INTO oauth_client_keys (id, client_id, kid, alg, jwk) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(key.id)
        .bind(client.id.0)
        .bind(&key.kid)
        .bind(&key.alg)
        .bind(&key.jwk)
        .execute(&mut **tx)
        .await?;
    }
    let row = sqlx::query(
        "SELECT id, tenant_id, app_id, name, client_type, allowed_scopes, \
                allowed_algorithms, jwks_url, workload_issuer, workload_audience, \
                workload_subject_patterns, aws_role_arn, created_at::text AS created_at, \
                revoked_at::text AS revoked_at, expires_at::text AS expires_at, \
                last_used_at::text AS last_used_at, \
                (expires_at IS NOT NULL AND expires_at <= now()) AS expired, \
                registration_source, registration_token_id, external_client_id \
         FROM oauth_clients WHERE id = $1",
    )
    .bind(client.id.0)
    .fetch_one(&mut **tx)
    .await?;
    let mut record = client_from_row(&row)?;
    record.keys = oauth_client_keys_tx(tx, client.id, false).await?;
    Ok(record)
}

async fn oauth_client_keys_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    client_id: OAuthClientId,
    include_expired: bool,
) -> Result<Vec<OAuthClientKeyRecord>, StoreError> {
    let rows = sqlx::query(
        "SELECT id, kid, alg, jwk, expires_at::text AS expires_at, \
                revoked_at::text AS revoked_at, created_at::text AS created_at \
         FROM oauth_client_keys \
         WHERE client_id = $1 AND revoked_at IS NULL \
           AND ($2 OR expires_at IS NULL OR expires_at > now()) \
         ORDER BY created_at, id",
    )
    .bind(client_id.0)
    .bind(include_expired)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(OAuthClientKeyRecord {
                id: row.try_get("id")?,
                kid: row.try_get("kid")?,
                alg: row.try_get("alg")?,
                jwk: row.try_get("jwk")?,
                expires_at: row.try_get("expires_at")?,
                revoked_at: row.try_get("revoked_at")?,
                created_at: row.try_get("created_at")?,
            })
        })
        .collect()
}

impl Store {
    /// Registers an OAuth client, optional initial secret, and optional initial keys.
    pub async fn create_oauth_client(
        &self,
        client: &NewOAuthClient,
        secret: Option<(Uuid, &[u8])>,
        keys: &[NewOAuthClientKey],
    ) -> Result<OAuthClientRecord, StoreError> {
        let mut tx = self.pool.begin().await?;
        let record = create_oauth_client_tx(&mut tx, client, secret, keys).await?;
        tx.commit().await?;
        Ok(record)
    }

    /// Returns an OAuth client and its key metadata by identifier.
    pub async fn get_oauth_client(
        &self,
        id: OAuthClientId,
    ) -> Result<Option<OAuthClientRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT id, tenant_id, app_id, name, client_type, allowed_scopes, \
                    allowed_algorithms, jwks_url, workload_issuer, workload_audience, \
                    workload_subject_patterns, aws_role_arn, created_at::text AS created_at, \
                    revoked_at::text AS revoked_at, expires_at::text AS expires_at, \
                    last_used_at::text AS last_used_at, \
                    (expires_at IS NOT NULL AND expires_at <= now()) AS expired, \
                    registration_source, registration_token_id, external_client_id \
             FROM oauth_clients WHERE id = $1",
        )
        .bind(id.0)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let mut record = client_from_row(&row)?;
        record.keys = self.oauth_client_keys(id, false).await?;
        Ok(Some(record))
    }

    async fn oauth_client_keys(
        &self,
        client_id: OAuthClientId,
        include_expired: bool,
    ) -> Result<Vec<OAuthClientKeyRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, kid, alg, jwk, expires_at::text AS expires_at, \
                    revoked_at::text AS revoked_at, created_at::text AS created_at \
             FROM oauth_client_keys \
             WHERE client_id = $1 AND revoked_at IS NULL \
               AND ($2 OR expires_at IS NULL OR expires_at > now()) \
             ORDER BY created_at, id",
        )
        .bind(client_id.0)
        .bind(include_expired)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(OAuthClientKeyRecord {
                    id: row.try_get("id")?,
                    kid: row.try_get("kid")?,
                    alg: row.try_get("alg")?,
                    jwk: row.try_get("jwk")?,
                    expires_at: row.try_get("expires_at")?,
                    revoked_at: row.try_get("revoked_at")?,
                    created_at: row.try_get("created_at")?,
                })
            })
            .collect()
    }

    /// Lists OAuth clients, optionally filtered by tenant or app.
    pub async fn list_oauth_clients(
        &self,
        tenant_id: Option<TenantId>,
        app_id: Option<AppId>,
    ) -> Result<Vec<OAuthClientRecord>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, tenant_id, app_id, name, client_type, allowed_scopes, \
                    allowed_algorithms, jwks_url, workload_issuer, workload_audience, \
                    workload_subject_patterns, aws_role_arn, created_at::text AS created_at, \
                    revoked_at::text AS revoked_at, expires_at::text AS expires_at, \
                    last_used_at::text AS last_used_at, \
                    (expires_at IS NOT NULL AND expires_at <= now()) AS expired, \
                    registration_source, registration_token_id, external_client_id \
             FROM oauth_clients \
             WHERE ($1::uuid IS NULL OR tenant_id = $1) \
               AND ($2::uuid IS NULL OR app_id = $2) \
             ORDER BY created_at, id",
        )
        .bind(tenant_id.map(|id| id.0))
        .bind(app_id.map(|id| id.0))
        .fetch_all(&self.pool)
        .await?;
        let mut clients = Vec::with_capacity(rows.len());
        for row in &rows {
            let mut record = client_from_row(row)?;
            record.keys = self.oauth_client_keys(record.id, false).await?;
            clients.push(record);
        }
        Ok(clients)
    }

    /// Lists OAuth clients for one tenant app newest first using the previous page's last id.
    pub async fn list_oauth_clients_page(
        &self,
        tenant_id: TenantId,
        app_id: AppId,
        limit: i64,
        cursor: Option<OAuthClientId>,
    ) -> Result<Vec<OAuthClientRecord>, StoreError> {
        let limit = limit.clamp(1, 100);
        let rows = if let Some(cursor) = cursor {
            sqlx::query(
                "SELECT id, tenant_id, app_id, name, client_type, allowed_scopes, \
                        allowed_algorithms, jwks_url, workload_issuer, workload_audience, \
                        workload_subject_patterns, aws_role_arn, created_at::text AS created_at, \
                        revoked_at::text AS revoked_at, expires_at::text AS expires_at, \
                        last_used_at::text AS last_used_at, \
                        (expires_at IS NOT NULL AND expires_at <= now()) AS expired, \
                        registration_source, registration_token_id, external_client_id \
                 FROM oauth_clients \
                 WHERE tenant_id = $3 AND app_id = $4 \
                   AND (created_at, id) < \
                       (SELECT created_at, id FROM oauth_clients \
                        WHERE id = $2 AND tenant_id = $3 AND app_id = $4) \
                 ORDER BY created_at DESC, id DESC LIMIT $1",
            )
            .bind(limit)
            .bind(cursor.0)
            .bind(tenant_id.0)
            .bind(app_id.0)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query(
                "SELECT id, tenant_id, app_id, name, client_type, allowed_scopes, \
                        allowed_algorithms, jwks_url, workload_issuer, workload_audience, \
                        workload_subject_patterns, aws_role_arn, created_at::text AS created_at, \
                        revoked_at::text AS revoked_at, expires_at::text AS expires_at, \
                        last_used_at::text AS last_used_at, \
                        (expires_at IS NOT NULL AND expires_at <= now()) AS expired, \
                        registration_source, registration_token_id, external_client_id \
                 FROM oauth_clients \
                 WHERE tenant_id = $2 AND app_id = $3 \
                 ORDER BY created_at DESC, id DESC LIMIT $1",
            )
            .bind(limit)
            .bind(tenant_id.0)
            .bind(app_id.0)
            .fetch_all(&self.pool)
            .await?
        };
        let mut clients = Vec::with_capacity(rows.len());
        for row in &rows {
            let mut record = client_from_row(row)?;
            record.keys = self.oauth_client_keys(record.id, false).await?;
            clients.push(record);
        }
        Ok(clients)
    }

    /// Returns the client and tenant state used during token endpoint authentication.
    pub async fn oauth_client_auth_record(
        &self,
        id: OAuthClientId,
    ) -> Result<Option<OAuthClientAuthRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT c.id, c.tenant_id, c.app_id, c.name, c.client_type, c.allowed_scopes, \
                    c.allowed_algorithms, c.jwks_url, c.workload_issuer, c.workload_audience, \
                    c.workload_subject_patterns, c.aws_role_arn, c.created_at::text AS created_at, \
                    c.revoked_at::text AS revoked_at, c.expires_at::text AS expires_at, \
                    c.last_used_at::text AS last_used_at, \
                    (c.expires_at IS NOT NULL AND c.expires_at <= now()) AS expired, \
                    c.registration_source, c.registration_token_id, c.external_client_id, \
                    t.state AS tenant_state \
             FROM oauth_clients c JOIN tenants t ON t.id = c.tenant_id \
             WHERE c.id = $1",
        )
        .bind(id.0)
        .fetch_optional(&self.pool)
        .await?;
        self.oauth_client_auth_record_from_row(row, id).await
    }

    /// Returns the client and tenant state for a client ID metadata document client.
    pub async fn oauth_client_auth_record_by_external_id(
        &self,
        external_client_id: &str,
    ) -> Result<Option<OAuthClientAuthRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT c.id, c.tenant_id, c.app_id, c.name, c.client_type, c.allowed_scopes, \
                    c.allowed_algorithms, c.jwks_url, c.workload_issuer, c.workload_audience, \
                    c.workload_subject_patterns, c.aws_role_arn, c.created_at::text AS created_at, \
                    c.revoked_at::text AS revoked_at, c.expires_at::text AS expires_at, \
                    c.last_used_at::text AS last_used_at, \
                    (c.expires_at IS NOT NULL AND c.expires_at <= now()) AS expired, \
                    c.registration_source, c.registration_token_id, c.external_client_id, \
                    t.state AS tenant_state \
             FROM oauth_clients c JOIN tenants t ON t.id = c.tenant_id \
             WHERE c.external_client_id = $1",
        )
        .bind(external_client_id)
        .fetch_optional(&self.pool)
        .await?;
        let id = row
            .as_ref()
            .map(|row| row.try_get("id").map(OAuthClientId))
            .transpose()?;
        let Some(id) = id else {
            return Ok(None);
        };
        self.oauth_client_auth_record_from_row(row, id).await
    }

    async fn oauth_client_auth_record_from_row(
        &self,
        row: Option<sqlx::postgres::PgRow>,
        id: OAuthClientId,
    ) -> Result<Option<OAuthClientAuthRecord>, StoreError> {
        let Some(row) = row else {
            return Ok(None);
        };
        let tenant_state = parse_tenant_state(Some(row.try_get("tenant_state")?))?
            .ok_or_else(|| StoreError::InvalidData("missing tenant state".into()))?;
        let mut client = client_from_row(&row)?;
        client.keys = self.oauth_client_keys(id, false).await?;
        Ok(Some(OAuthClientAuthRecord {
            client,
            tenant_state,
        }))
    }

    /// Verifies an active secret hash for an OAuth client and records last use.
    pub async fn authenticate_oauth_secret(
        &self,
        client_id: OAuthClientId,
        secret_hash: &[u8],
    ) -> Result<bool, StoreError> {
        let row = sqlx::query(
            "UPDATE oauth_client_secrets s SET last_used_at = now() \
             FROM oauth_clients c \
             WHERE s.client_id = c.id AND s.client_id = $1 AND s.secret_hash = $2 \
               AND s.revoked_at IS NULL \
               AND (s.expires_at IS NULL OR s.expires_at > now()) \
               AND c.revoked_at IS NULL AND c.client_type = 'secret' \
               AND (c.expires_at IS NULL OR c.expires_at > now()) \
             RETURNING s.id",
        )
        .bind(client_id.0)
        .bind(secret_hash)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.is_some())
    }

    /// Issues a short-lived access token for an authenticated client.
    #[allow(clippy::too_many_arguments)]
    pub async fn issue_oauth_token(
        &self,
        token_id: Uuid,
        token_hash: &[u8],
        client_id: OAuthClientId,
        principal_id: PrincipalId,
        tenant_id: TenantId,
        app_id: AppId,
        scopes: &[String],
        ttl_seconds: i64,
        refresh_client_ttl_seconds: Option<i64>,
    ) -> Result<String, StoreError> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT c.revoked_at IS NOT NULL AS revoked, \
                    (c.expires_at IS NOT NULL AND c.expires_at <= now()) AS expired, t.state \
             FROM oauth_clients c JOIN tenants t ON t.id = c.tenant_id \
             WHERE c.id = $1 FOR SHARE OF c, t",
        )
        .bind(client_id.0)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Err(StoreError::NotFound("oauth client not found".into()));
        };
        let revoked: bool = row.try_get("revoked")?;
        let expired: bool = row.try_get("expired")?;
        let state: String = row.try_get("state")?;
        if revoked || expired || state != TenantState::Active.as_str() {
            return Err(StoreError::Forbidden(
                "oauth client or tenant is not active".into(),
            ));
        }
        sqlx::query(
            "UPDATE oauth_clients SET last_used_at = now(), \
                    expires_at = CASE \
                        WHEN expires_at IS NOT NULL AND $2::bigint IS NOT NULL \
                        THEN now() + ($2 * interval '1 second') \
                        ELSE expires_at END \
             WHERE id = $1",
        )
        .bind(client_id.0)
        .bind(refresh_client_ttl_seconds)
        .execute(&mut *tx)
        .await?;
        let expires_at: String = sqlx::query_scalar(
            "INSERT INTO oauth_tokens \
             (id, token_hash, client_id, principal_id, tenant_id, app_id, scopes, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, now() + ($8 * interval '1 second')) \
             RETURNING expires_at::text",
        )
        .bind(token_id)
        .bind(token_hash)
        .bind(client_id.0)
        .bind(principal_id.0)
        .bind(tenant_id.0)
        .bind(app_id.0)
        .bind(scopes)
        .bind(ttl_seconds)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(expires_at)
    }

    /// Resolves a DB-checked, active access token to its app principal and scopes.
    pub async fn authenticate_oauth_token(
        &self,
        token_hash: &[u8],
    ) -> Result<Option<OAuthTokenPrincipal>, StoreError> {
        let row = sqlx::query(
            "SELECT t.id, t.client_id, t.principal_id, t.tenant_id, t.app_id, t.scopes, \
                    tn.state AS tenant_state \
             FROM oauth_tokens t \
             JOIN oauth_clients c ON c.id = t.client_id \
             JOIN tenants tn ON tn.id = t.tenant_id \
             WHERE t.token_hash = $1 \
               AND t.revoked_at IS NULL AND t.expires_at > now() \
               AND c.revoked_at IS NULL AND t.scopes <@ c.allowed_scopes \
               AND (c.expires_at IS NULL OR c.expires_at > now())",
        )
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let token_id: Uuid = row.try_get("id")?;
        sqlx::query("UPDATE oauth_tokens SET last_used_at = now() WHERE id = $1")
            .bind(token_id)
            .execute(&self.pool)
            .await?;
        let state: String = row.try_get("tenant_state")?;
        let tenant_state = TenantState::parse(&state)
            .ok_or_else(|| StoreError::InvalidData(format!("invalid tenant state '{state}'")))?;
        Ok(Some(OAuthTokenPrincipal {
            client_id: OAuthClientId(row.try_get("client_id")?),
            principal_id: PrincipalId(row.try_get("principal_id")?),
            tenant_id: TenantId(row.try_get("tenant_id")?),
            app_id: AppId(row.try_get("app_id")?),
            scopes: row.try_get("scopes")?,
            tenant_state,
        }))
    }

    /// Issues a replacement secret, keeping the previous secret valid for the overlap.
    pub async fn rotate_oauth_client_secret(
        &self,
        client_id: OAuthClientId,
        new_secret_id: Uuid,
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
            "SELECT client_type, revoked_at IS NOT NULL AS revoked \
             FROM oauth_clients WHERE id = $1 FOR UPDATE",
        )
        .bind(client_id.0)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Ok(false);
        };
        let kind: String = row.try_get("client_type")?;
        if kind != "secret" {
            return Err(StoreError::Validation(
                "only secret clients rotate a client secret".into(),
            ));
        }
        if row.try_get::<bool, _>("revoked")? {
            return Err(StoreError::Conflict("oauth client is revoked".into()));
        }
        sqlx::query(
            "INSERT INTO oauth_client_secrets (id, client_id, secret_hash) VALUES ($1, $2, $3)",
        )
        .bind(new_secret_id)
        .bind(client_id.0)
        .bind(new_secret_hash)
        .execute(&mut *tx)
        .await?;
        if overlap_seconds == 0 {
            sqlx::query(
                "UPDATE oauth_client_secrets SET revoked_at = now(), \
                     expires_at = LEAST(COALESCE(expires_at, now()), now()) \
                 WHERE client_id = $1 AND id <> $2 AND revoked_at IS NULL",
            )
            .bind(client_id.0)
            .bind(new_secret_id)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                "UPDATE oauth_client_secrets SET expires_at = LEAST(\
                     COALESCE(expires_at, now() + ($3 * interval '1 second')), \
                     now() + ($3 * interval '1 second')) \
                 WHERE client_id = $1 AND id <> $2 AND revoked_at IS NULL",
            )
            .bind(client_id.0)
            .bind(new_secret_id)
            .bind(overlap_seconds)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Adds a replacement signing key and expires older keys after the overlap.
    pub async fn rotate_oauth_client_key(
        &self,
        client_id: OAuthClientId,
        key: &NewOAuthClientKey,
        overlap_seconds: i64,
    ) -> Result<bool, StoreError> {
        if overlap_seconds < 0 {
            return Err(StoreError::Validation(
                "rotation overlap must not be negative".into(),
            ));
        }
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT client_type, revoked_at IS NOT NULL AS revoked \
             FROM oauth_clients WHERE id = $1 FOR UPDATE",
        )
        .bind(client_id.0)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Ok(false);
        };
        let kind: String = row.try_get("client_type")?;
        if kind != "private_key_jwt" {
            return Err(StoreError::Validation(
                "only private_key_jwt clients register signing keys".into(),
            ));
        }
        if row.try_get::<bool, _>("revoked")? {
            return Err(StoreError::Conflict("oauth client is revoked".into()));
        }
        let duplicate: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM oauth_client_keys \
             WHERE client_id = $1 AND kid = $2 AND revoked_at IS NULL \
               AND (expires_at IS NULL OR expires_at > now()))",
        )
        .bind(client_id.0)
        .bind(&key.kid)
        .fetch_one(&mut *tx)
        .await?;
        if duplicate {
            return Err(StoreError::Conflict(
                "an active signing key already uses this kid".into(),
            ));
        }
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
        if overlap_seconds == 0 {
            sqlx::query(
                "UPDATE oauth_client_keys SET revoked_at = now(), \
                     expires_at = LEAST(COALESCE(expires_at, now()), now()) \
                 WHERE client_id = $1 AND id <> $2 AND revoked_at IS NULL",
            )
            .bind(client_id.0)
            .bind(key.id)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                "UPDATE oauth_client_keys SET expires_at = LEAST(\
                     COALESCE(expires_at, now() + ($3 * interval '1 second')), \
                     now() + ($3 * interval '1 second')) \
                 WHERE client_id = $1 AND id <> $2 AND revoked_at IS NULL",
            )
            .bind(client_id.0)
            .bind(key.id)
            .bind(overlap_seconds)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Revokes an OAuth client and all of its credentials and tokens immediately.
    pub async fn revoke_oauth_client(&self, id: OAuthClientId) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin().await?;
        let found: Option<Uuid> = sqlx::query_scalar(
            "UPDATE oauth_clients SET revoked_at = now() \
             WHERE id = $1 AND revoked_at IS NULL RETURNING id",
        )
        .bind(id.0)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(_) = found else {
            return Ok(false);
        };
        for statement in [
            "UPDATE oauth_client_secrets SET revoked_at = now() \
             WHERE client_id = $1 AND revoked_at IS NULL",
            "UPDATE oauth_client_keys SET revoked_at = now() \
             WHERE client_id = $1 AND revoked_at IS NULL",
            "UPDATE oauth_tokens SET revoked_at = now() \
             WHERE client_id = $1 AND revoked_at IS NULL",
        ] {
            sqlx::query(statement).bind(id.0).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Records a JWT ID for replay protection. Returns `false` when it was already used.
    pub async fn record_oauth_replay(
        &self,
        client_id: OAuthClientId,
        jti: &str,
        expires_at: i64,
    ) -> Result<bool, StoreError> {
        sqlx::query("DELETE FROM oauth_assertion_replays WHERE expires_at <= now()")
            .execute(&self.pool)
            .await?;
        let inserted: Option<i32> = sqlx::query_scalar(
            "INSERT INTO oauth_assertion_replays (client_id, jti, expires_at) \
             VALUES ($1, $2, to_timestamp($3)) \
             ON CONFLICT (client_id, jti) DO NOTHING RETURNING 1",
        )
        .bind(client_id.0)
        .bind(jti)
        .bind(expires_at)
        .fetch_optional(&self.pool)
        .await?;
        Ok(inserted.is_some())
    }

    /// Releases a replay record after a verification attempt did not complete.
    pub async fn remove_oauth_replay(
        &self,
        client_id: OAuthClientId,
        jti: &str,
    ) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM oauth_assertion_replays WHERE client_id = $1 AND jti = $2")
            .bind(client_id.0)
            .bind(jti)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Expires unused dynamic OAuth clients and removes expired tokens and replay records.
    pub async fn prune_expired_oauth_state(&self) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        let expired_clients: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE oauth_clients SET revoked_at = now() \
             WHERE revoked_at IS NULL AND expires_at IS NOT NULL AND expires_at <= now() \
               AND registration_source <> 'management' \
             RETURNING id",
        )
        .fetch_all(&mut *tx)
        .await?;
        for client_id in &expired_clients {
            for statement in [
                "UPDATE oauth_client_secrets SET revoked_at = now() \
                 WHERE client_id = $1 AND revoked_at IS NULL",
                "UPDATE oauth_client_keys SET revoked_at = now() \
                 WHERE client_id = $1 AND revoked_at IS NULL",
                "UPDATE oauth_tokens SET revoked_at = now() \
                 WHERE client_id = $1 AND revoked_at IS NULL",
            ] {
                sqlx::query(statement)
                    .bind(client_id)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        sqlx::query("DELETE FROM oauth_tokens WHERE expires_at < now() - interval '1 day'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM oauth_assertion_replays WHERE expires_at <= now()")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}
