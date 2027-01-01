//! Sysadmin management for OAuth client-credentials clients.
//!
//! All handlers call `require_oauth_admin`, which is the single hook the later
//! scoped-admin/tenant-admin API slice can extend with `clients:manage` checks.

use axum::Json;
use axum::extract::{Path, Query, State};
use sap_domain::{AppId, OAuthClientId, OAuthClientKind, OAuthClientRegistrationSource, TenantId};
use sap_store::{
    NewAdminAudit, NewOAuthClient, NewOAuthClientKey, OAuthClientKeyRecord, OAuthClientRecord,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{
    AdminAccess, AuthCaller, AuthError, Caller, app_scopes, generate_api_key, hash_credential,
};
use crate::oauth::{validate_configured_key_url, validate_jwk_input};

/// Central admin check for OAuth client management.
///
/// OAuth tokens are denied explicitly (they never hold admin authority), then the
/// parent admin credential scope check applies. Later tenant-admin/scope slices can
/// extend this single helper.
pub(crate) fn require_oauth_admin(caller: &Caller, access: AdminAccess) -> Result<(), AuthError> {
    if caller.oauth_client {
        return Err(AuthError::Forbidden);
    }
    caller.require_admin(access)
}

fn client_audit_value(client: &OAuthClientRecord) -> Value {
    json!({
        "id": client.id.0,
        "app_id": client.app_id.0,
        "client_type": client.client_type.as_str(),
        "scopes": client.allowed_scopes,
        "aws_role_arn": client.aws_role_arn,
    })
}

async fn audit_oauth_change(
    state: &AppState,
    caller: &Caller,
    tenant_id: Option<TenantId>,
    action: &str,
    target_id: &str,
    before: Value,
    after: Value,
) -> Result<(), ApiError> {
    state
        .store
        .record_admin_audit(&NewAdminAudit {
            actor_principal_id: caller.principal_id,
            actor_key_id: caller.credential_id,
            reported_actor: caller.reported_actor.clone(),
            tenant_id,
            action: action.to_owned(),
            target_type: "oauth_client".to_owned(),
            target_id: target_id.to_owned(),
            details: json!({"before": before, "after": after}),
        })
        .await?;
    Ok(())
}

/// One registered public signing key supplied by an admin.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct OAuthJwkInput {
    /// Key identifier used in JWT headers.
    pub kid: String,
    /// Asymmetric algorithm the key signs with.
    pub alg: String,
    /// Public JWK document (private parameters are rejected).
    pub jwk: Value,
}

/// Request to register an OAuth client.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateOAuthClient {
    /// Owning app.
    pub app_id: Uuid,
    /// Display name.
    pub name: String,
    /// `secret`, `private_key_jwt`, `workload`, or `aws_role`.
    pub client_type: OAuthClientKind,
    /// App scopes the client may request.
    #[serde(default)]
    pub allowed_scopes: Vec<String>,
    /// Asymmetric algorithms allowed for assertions or workload tokens.
    #[serde(default)]
    pub allowed_algorithms: Vec<String>,
    /// JWKS URL for a signing-key client or workload issuer.
    #[serde(default)]
    pub jwks_url: Option<String>,
    /// Registered public signing keys for a `private_key_jwt` client.
    #[serde(default)]
    pub jwks: Vec<OAuthJwkInput>,
    /// Exact workload token issuer.
    #[serde(default)]
    pub workload_issuer: Option<String>,
    /// Exact workload token audience.
    #[serde(default)]
    pub workload_audience: Option<String>,
    /// Workload subject patterns (exact subjects or bounded wildcards).
    #[serde(default)]
    pub workload_subject_patterns: Vec<String>,
    /// Exact IAM role ARN for an `aws_role` client.
    #[serde(default)]
    pub aws_role_arn: Option<String>,
}

/// Public metadata for one registered signing key.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct OAuthClientKeyInfo {
    /// Key row identifier.
    pub id: Uuid,
    /// Key identifier used in JWT headers.
    pub kid: String,
    /// Signing algorithm.
    pub alg: String,
    /// Public JWK document.
    pub jwk: Value,
    /// Expiry of a rotated key's overlap window.
    pub expires_at: Option<String>,
    /// Revocation timestamp.
    pub revoked_at: Option<String>,
    /// Creation timestamp.
    pub created_at: String,
}

/// Non-secret OAuth client metadata.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct OAuthClientInfo {
    /// Client identifier used as the OAuth `client_id`.
    pub id: Uuid,
    /// Owning tenant.
    pub tenant_id: Uuid,
    /// Owning app.
    pub app_id: Uuid,
    /// Display name.
    pub name: String,
    /// Client authentication type.
    pub client_type: OAuthClientKind,
    /// Allowed app scopes.
    pub allowed_scopes: Vec<String>,
    /// Allowed assertion/token algorithms.
    pub allowed_algorithms: Vec<String>,
    /// Configured key URL, when managed externally.
    pub jwks_url: Option<String>,
    /// Exact workload token issuer.
    pub workload_issuer: Option<String>,
    /// Exact workload token audience.
    pub workload_audience: Option<String>,
    /// Workload subject patterns.
    pub workload_subject_patterns: Vec<String>,
    /// Exact IAM role ARN for an `aws_role` client.
    pub aws_role_arn: Option<String>,
    /// Active registered signing keys.
    pub keys: Vec<OAuthClientKeyInfo>,
    /// How the client was registered.
    pub registration_source: OAuthClientRegistrationSource,
    /// Registration token that allowed this dynamic client, when applicable.
    pub registration_token_id: Option<Uuid>,
    /// Client ID metadata document URL for metadata-document clients.
    pub metadata_document_url: Option<String>,
    /// Expiry timestamp for dynamically registered clients.
    pub expires_at: Option<String>,
    /// Last authentication or token issuance timestamp.
    pub last_used_at: Option<String>,
    /// Creation timestamp.
    pub created_at: String,
    /// Revocation timestamp.
    pub revoked_at: Option<String>,
}

/// Response returned when a client is created.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct CreatedOAuthClient {
    /// Client metadata.
    pub client: OAuthClientInfo,
    /// One-time client secret for secret clients.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
}

/// OAuth client list response.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct OAuthClientList {
    /// Registered clients.
    pub clients: Vec<OAuthClientInfo>,
}

/// Request to rotate a secret or add a replacement signing key.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RotateOAuthClient {
    /// How long the previous secret or key remains valid. Zero revokes it immediately.
    #[serde(default = "default_rotation_overlap")]
    pub overlap_seconds: i64,
    /// Replacement public signing key for a `private_key_jwt` client.
    #[serde(default)]
    pub jwk: Option<OAuthJwkInput>,
}

fn default_rotation_overlap() -> i64 {
    3600
}

/// Response returned after rotating a secret or signing key.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct RotatedOAuthClient {
    /// Updated client metadata.
    pub client: OAuthClientInfo,
    /// One-time replacement secret for secret clients.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    /// Newly registered key metadata for signing-key clients.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<OAuthClientKeyInfo>,
}

/// Response returned when a client is revoked.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct RevokedOAuthClient {
    /// Always true for a successful revocation.
    pub revoked: bool,
}

/// Optional list filters for OAuth clients.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct OAuthClientQuery {
    /// Filter by tenant.
    #[serde(default)]
    pub tenant_id: Option<Uuid>,
    /// Filter by app.
    #[serde(default)]
    pub app_id: Option<Uuid>,
}

pub(crate) fn key_info(key: OAuthClientKeyRecord) -> OAuthClientKeyInfo {
    OAuthClientKeyInfo {
        id: key.id,
        kid: key.kid,
        alg: key.alg,
        jwk: key.jwk,
        expires_at: key.expires_at,
        revoked_at: key.revoked_at,
        created_at: key.created_at,
    }
}

pub(crate) fn client_info(record: OAuthClientRecord) -> OAuthClientInfo {
    OAuthClientInfo {
        id: record.id.0,
        tenant_id: record.tenant_id.0,
        app_id: record.app_id.0,
        name: record.name,
        client_type: record.client_type,
        allowed_scopes: record.allowed_scopes,
        allowed_algorithms: record.allowed_algorithms,
        jwks_url: record.jwks_url,
        workload_issuer: record.workload_issuer,
        workload_audience: record.workload_audience,
        workload_subject_patterns: record.workload_subject_patterns,
        aws_role_arn: record.aws_role_arn,
        keys: record.keys.into_iter().map(key_info).collect(),
        registration_source: record.registration_source,
        registration_token_id: record.registration_token_id,
        metadata_document_url: record.external_client_id,
        expires_at: record.expires_at,
        last_used_at: record.last_used_at,
        created_at: record.created_at,
        revoked_at: record.revoked_at,
    }
}

/// Validated OAuth client creation input shared by admin and tenant routes.
pub(crate) struct PreparedOAuthClient {
    /// New client row to insert.
    pub client: NewOAuthClient,
    /// Optional one-time secret value, row id, and hash.
    pub secret: Option<(Uuid, String, Vec<u8>)>,
    /// Initial public signing keys.
    pub keys: Vec<NewOAuthClientKey>,
}

pub(crate) fn validate_scopes(
    scopes: &[String],
    bound: Option<&std::collections::HashSet<String>>,
) -> Result<Vec<String>, ApiError> {
    let app_scopes = app_scopes();
    let mut validated = Vec::new();
    for scope in scopes {
        if !app_scopes.contains(scope) {
            return Err(ApiError::BadRequest(format!(
                "OAuth clients may only use app scopes; invalid scope: {scope}"
            )));
        }
        if bound.is_some_and(|allowed| !allowed.contains(scope)) {
            return Err(ApiError::Forbidden);
        }
        if !validated.contains(scope) {
            validated.push(scope.clone());
        }
    }
    Ok(validated)
}

/// Validates and prepares an OAuth client create request.
pub(crate) fn prepare_oauth_client(
    request: CreateOAuthClient,
    scope_bound: Option<&std::collections::HashSet<String>>,
) -> Result<PreparedOAuthClient, ApiError> {
    let CreateOAuthClient {
        app_id,
        name,
        client_type,
        allowed_scopes,
        allowed_algorithms,
        jwks_url,
        jwks,
        workload_issuer,
        workload_audience,
        workload_subject_patterns,
        aws_role_arn,
    } = request;
    if name.trim().is_empty() || name.chars().count() > 200 {
        return Err(ApiError::BadRequest(
            "OAuth client name must contain 1 to 200 characters".into(),
        ));
    }
    let allowed_scopes = validate_scopes(&allowed_scopes, scope_bound)?;
    let id = OAuthClientId(Uuid::now_v7());
    let mut secret: Option<(Uuid, String, Vec<u8>)> = None;
    let mut keys = Vec::new();
    let (
        allowed_algorithms,
        jwks_url,
        workload_issuer,
        workload_audience,
        workload_subject_patterns,
        aws_role_arn,
    ) = match client_type {
        OAuthClientKind::Secret => {
            if !allowed_algorithms.is_empty()
                || jwks_url.is_some()
                || !jwks.is_empty()
                || workload_issuer.is_some()
                || workload_audience.is_some()
                || !workload_subject_patterns.is_empty()
                || aws_role_arn.is_some()
            {
                return Err(ApiError::BadRequest(
                    "secret clients only take allowed_scopes".into(),
                ));
            }
            let value = generate_api_key("sapcs_");
            let hash = hash_credential(&value);
            secret = Some((Uuid::now_v7(), value, hash));
            (Vec::new(), None, None, None, Vec::new(), None)
        }
        OAuthClientKind::PrivateKeyJwt => {
            if workload_issuer.is_some()
                || workload_audience.is_some()
                || !workload_subject_patterns.is_empty()
                || aws_role_arn.is_some()
            {
                return Err(ApiError::BadRequest(
                    "private_key_jwt clients do not take workload trust rules".into(),
                ));
            }
            let algorithms = validate_algorithms(&allowed_algorithms)?;
            match (jwks_url.as_deref(), jwks.is_empty()) {
                (Some(url), true) => {
                    validate_configured_key_url(url).map_err(ApiError::BadRequest)?;
                }
                (None, false) => {
                    keys = validate_keys(&jwks, &algorithms)?;
                }
                _ => {
                    return Err(ApiError::BadRequest(
                        "private_key_jwt clients require exactly one of jwks or jwks_url".into(),
                    ));
                }
            }
            (algorithms, jwks_url, None, None, Vec::new(), None)
        }
        OAuthClientKind::Workload => {
            if !jwks.is_empty() {
                return Err(ApiError::BadRequest(
                    "workload clients use jwks_url, not registered jwks".into(),
                ));
            }
            if aws_role_arn.is_some() {
                return Err(ApiError::BadRequest(
                    "workload clients do not take aws_role_arn".into(),
                ));
            }
            let algorithms = validate_algorithms(&allowed_algorithms)?;
            let url = jwks_url
                .as_deref()
                .ok_or_else(|| ApiError::BadRequest("workload clients require jwks_url".into()))?;
            validate_configured_key_url(url).map_err(ApiError::BadRequest)?;
            let issuer = workload_issuer
                .as_deref()
                .filter(|issuer| !issuer.trim().is_empty() && issuer.len() <= 1024)
                .ok_or_else(|| ApiError::BadRequest("workload_issuer is required".into()))?;
            let audience = workload_audience
                .as_deref()
                .filter(|audience| !audience.trim().is_empty() && audience.len() <= 512)
                .ok_or_else(|| ApiError::BadRequest("workload_audience is required".into()))?;
            if workload_subject_patterns.is_empty() {
                return Err(ApiError::BadRequest(
                    "workload_subject_patterns must not be empty".into(),
                ));
            }
            for pattern in &workload_subject_patterns {
                sap_domain::validate_subject_pattern(pattern).map_err(ApiError::BadRequest)?;
            }
            (
                algorithms,
                jwks_url,
                Some(issuer.to_owned()),
                Some(audience.to_owned()),
                workload_subject_patterns,
                None,
            )
        }
        OAuthClientKind::AwsRole => {
            if !allowed_algorithms.is_empty()
                || jwks_url.is_some()
                || !jwks.is_empty()
                || workload_issuer.is_some()
                || workload_audience.is_some()
                || !workload_subject_patterns.is_empty()
            {
                return Err(ApiError::BadRequest(
                    "aws_role clients only take allowed_scopes and aws_role_arn".into(),
                ));
            }
            let role_arn = aws_role_arn
                .as_deref()
                .ok_or_else(|| ApiError::BadRequest("aws_role_arn is required".into()))?;
            sap_domain::AwsRoleArn::parse(role_arn).map_err(ApiError::BadRequest)?;
            (
                Vec::new(),
                None,
                None,
                None,
                Vec::new(),
                Some(role_arn.to_owned()),
            )
        }
    };
    Ok(PreparedOAuthClient {
        client: NewOAuthClient {
            id,
            app_id: AppId(app_id),
            name,
            client_type,
            allowed_scopes,
            allowed_algorithms,
            jwks_url,
            workload_issuer,
            workload_audience,
            workload_subject_patterns,
            aws_role_arn,
            registration_source: OAuthClientRegistrationSource::Management,
            registration_token_id: None,
            registration_access_token_hash: None,
            external_client_id: None,
            expires_at: None,
        },
        secret,
        keys,
    })
}

pub(crate) fn validate_algorithms(algorithms: &[String]) -> Result<Vec<String>, ApiError> {
    if algorithms.is_empty() {
        return Err(ApiError::BadRequest(
            "signing-key and workload clients require allowed_algorithms".into(),
        ));
    }
    let mut validated = Vec::new();
    for algorithm in algorithms {
        if !sap_domain::validate_oauth_algorithm(algorithm) {
            return Err(ApiError::BadRequest(format!(
                "unsupported OAuth signing algorithm: {algorithm}"
            )));
        }
        if !validated.contains(algorithm) {
            validated.push(algorithm.clone());
        }
    }
    Ok(validated)
}

pub(crate) fn validate_keys(
    keys: &[OAuthJwkInput],
    allowed_algorithms: &[String],
) -> Result<Vec<NewOAuthClientKey>, ApiError> {
    let mut seen = std::collections::HashSet::new();
    let mut validated = Vec::with_capacity(keys.len());
    for key in keys {
        if !seen.insert(key.kid.clone()) {
            return Err(ApiError::BadRequest("duplicate signing key kid".into()));
        }
        if !allowed_algorithms.iter().any(|alg| alg == &key.alg) {
            return Err(ApiError::BadRequest(format!(
                "signing key algorithm is not in allowed_algorithms: {}",
                key.alg
            )));
        }
        let _ = validate_jwk_input(&key.kid, &key.alg, &key.jwk).map_err(ApiError::BadRequest)?;
        validated.push(NewOAuthClientKey {
            id: Uuid::now_v7(),
            kid: key.kid.clone(),
            alg: key.alg.clone(),
            jwk: key.jwk.clone(),
        });
    }
    Ok(validated)
}

#[utoipa::path(
    get,
    path = "/v1/admin/oauth-clients",
    operation_id = "listOAuthClients",
    tag = "admin",
    summary = "List OAuth clients",
    params(OAuthClientQuery),
    responses((status = 200, description = "Successful response", body = OAuthClientList))
)]
pub(crate) async fn list_oauth_clients(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<OAuthClientQuery>,
) -> Result<Json<OAuthClientList>, ApiError> {
    require_oauth_admin(&caller, AdminAccess::TenantsRead)?;
    let clients = state
        .store
        .list_oauth_clients(query.tenant_id.map(TenantId), query.app_id.map(AppId))
        .await?
        .into_iter()
        .map(client_info)
        .collect();
    Ok(Json(OAuthClientList { clients }))
}

#[utoipa::path(
    post,
    path = "/v1/admin/oauth-clients",
    operation_id = "createOAuthClient",
    tag = "admin",
    summary = "Register an OAuth client",
    request_body = CreateOAuthClient,
    responses((status = 200, description = "Successful response", body = CreatedOAuthClient))
)]
pub(crate) async fn create_oauth_client(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Json(request): Json<CreateOAuthClient>,
) -> Result<Json<CreatedOAuthClient>, ApiError> {
    require_oauth_admin(&caller, AdminAccess::TenantsWrite)?;
    let prepared = prepare_oauth_client(request, None)?;
    let record = state
        .store
        .create_oauth_client(
            &prepared.client,
            prepared
                .secret
                .as_ref()
                .map(|(secret_id, _, hash)| (*secret_id, hash.as_slice())),
            &prepared.keys,
        )
        .await?;
    audit_oauth_change(
        &state,
        &caller,
        Some(record.tenant_id),
        "oauth_client.create",
        &prepared.client.id.to_string(),
        Value::Null,
        client_audit_value(&record),
    )
    .await?;
    Ok(Json(CreatedOAuthClient {
        client: client_info(record),
        secret: prepared.secret.map(|(_, value, _)| value),
    }))
}

#[utoipa::path(
    get,
    path = "/v1/admin/oauth-clients/{client_id}",
    operation_id = "getOAuthClient",
    tag = "admin",
    summary = "Get an OAuth client",
    params(("client_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = OAuthClientInfo))
)]
pub(crate) async fn get_oauth_client(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(client_id): Path<Uuid>,
) -> Result<Json<OAuthClientInfo>, ApiError> {
    require_oauth_admin(&caller, AdminAccess::TenantsRead)?;
    let record = state
        .store
        .get_oauth_client(OAuthClientId(client_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("oauth client not found".into()))?;
    Ok(Json(client_info(record)))
}

#[utoipa::path(
    post,
    path = "/v1/admin/oauth-clients/{client_id}/rotate",
    operation_id = "rotateOAuthClient",
    tag = "admin",
    summary = "Rotate an OAuth client secret or signing key",
    params(("client_id" = Uuid, Path)),
    request_body = RotateOAuthClient,
    responses((status = 200, description = "Successful response", body = RotatedOAuthClient))
)]
pub(crate) async fn rotate_oauth_client(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(client_id): Path<Uuid>,
    Json(request): Json<RotateOAuthClient>,
) -> Result<Json<RotatedOAuthClient>, ApiError> {
    require_oauth_admin(&caller, AdminAccess::TenantsWrite)?;
    if !(0..=31_536_000).contains(&request.overlap_seconds) {
        return Err(ApiError::BadRequest(
            "overlap_seconds must be between 0 and 31536000".into(),
        ));
    }
    let client_id = OAuthClientId(client_id);
    let record = state
        .store
        .oauth_client_auth_record(client_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("oauth client not found".into()))?;
    if record.client.revoked_at.is_some() {
        return Err(ApiError::Conflict("oauth client is revoked".into()));
    }
    let mut secret = None;
    let mut new_key = None;
    match record.client.client_type {
        OAuthClientKind::Secret => {
            if request.jwk.is_some() {
                return Err(ApiError::BadRequest(
                    "secret clients rotate a generated secret, not a signing key".into(),
                ));
            }
            let value = generate_api_key("sapcs_");
            let rotated = state
                .store
                .rotate_oauth_client_secret(
                    client_id,
                    Uuid::now_v7(),
                    &hash_credential(&value),
                    request.overlap_seconds,
                )
                .await?;
            if !rotated {
                return Err(ApiError::NotFound("oauth client not found".into()));
            }
            secret = Some(value);
        }
        OAuthClientKind::PrivateKeyJwt => {
            let jwk = request.jwk.ok_or_else(|| {
                ApiError::BadRequest("private_key_jwt rotation requires a replacement jwk".into())
            })?;
            if !record
                .client
                .allowed_algorithms
                .iter()
                .any(|alg| alg == &jwk.alg)
            {
                return Err(ApiError::BadRequest(format!(
                    "signing key algorithm is not in allowed_algorithms: {}",
                    jwk.alg
                )));
            }
            let _ =
                validate_jwk_input(&jwk.kid, &jwk.alg, &jwk.jwk).map_err(ApiError::BadRequest)?;
            let key = NewOAuthClientKey {
                id: Uuid::now_v7(),
                kid: jwk.kid,
                alg: jwk.alg,
                jwk: jwk.jwk,
            };
            let rotated = state
                .store
                .rotate_oauth_client_key(client_id, &key, request.overlap_seconds)
                .await?;
            if !rotated {
                return Err(ApiError::NotFound("oauth client not found".into()));
            }
            new_key = Some(key);
        }
        OAuthClientKind::Workload => {
            return Err(ApiError::BadRequest(
                "workload clients rotate keys at their issuer JWKS URL".into(),
            ));
        }
        OAuthClientKind::AwsRole => {
            return Err(ApiError::BadRequest(
                "aws_role clients have no rotating credential; update or revoke the role mapping"
                    .into(),
            ));
        }
    }
    let updated = state
        .store
        .get_oauth_client(client_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("oauth client not found".into()))?;
    let key_info = new_key.as_ref().and_then(|key| {
        updated
            .keys
            .iter()
            .find(|entry| entry.id == key.id)
            .cloned()
            .map(key_info)
    });
    let mut after = client_audit_value(&updated);
    after["overlap_seconds"] = json!(request.overlap_seconds);
    audit_oauth_change(
        &state,
        &caller,
        Some(record.client.tenant_id),
        "oauth_client.rotate",
        &client_id.to_string(),
        client_audit_value(&record.client),
        after,
    )
    .await?;
    Ok(Json(RotatedOAuthClient {
        client: client_info(updated),
        secret,
        key: key_info,
    }))
}

#[utoipa::path(
    delete,
    path = "/v1/admin/oauth-clients/{client_id}",
    operation_id = "revokeOAuthClient",
    tag = "admin",
    summary = "Revoke an OAuth client",
    params(("client_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = RevokedOAuthClient))
)]
pub(crate) async fn revoke_oauth_client(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(client_id): Path<Uuid>,
) -> Result<Json<RevokedOAuthClient>, ApiError> {
    require_oauth_admin(&caller, AdminAccess::TenantsWrite)?;
    let before = state
        .store
        .get_oauth_client(OAuthClientId(client_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("oauth client not found".into()))?;
    let revoked = state
        .store
        .revoke_oauth_client(OAuthClientId(client_id))
        .await?;
    if !revoked {
        return Err(ApiError::NotFound("oauth client not found".into()));
    }
    audit_oauth_change(
        &state,
        &caller,
        Some(before.tenant_id),
        "oauth_client.revoke",
        &client_id.to_string(),
        client_audit_value(&before),
        json!({"id": client_id, "revoked": true}),
    )
    .await?;
    Ok(Json(RevokedOAuthClient { revoked: true }))
}
