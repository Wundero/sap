//! Dynamic OAuth client registration: tenant registration tokens, RFC 7591/7592,
//! and client ID metadata documents.

use std::collections::HashSet;

use axum::Json;
use axum::body::{Bytes, to_bytes};
use axum::extract::{Path, Query, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, PRAGMA, RETRY_AFTER, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use sap_domain::{
    ApiKeyId, AppId, OAuthClientId, OAuthClientKind, OAuthClientRegistrationSource, PrincipalId,
    TenantId,
};
use sap_store::{
    NewAdminAudit, NewOAuthRegistrationToken, OAuthClientRecord, OAuthClientUpdate,
    OAuthRegistrationTokenRecord, StoreError,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{Action, AuthCaller, app_scopes, bearer, generate_api_key, hash_credential};
use crate::oauth_admin::{
    CreateOAuthClient, OAuthClientInfo, OAuthJwkInput, PreparedOAuthClient, client_info,
    prepare_oauth_client, validate_scopes,
};
use crate::tenant_api::{CursorQuery, require_app};

/// Request to create a tenant OAuth registration token for an app.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateRegistrationToken {
    /// Display name for the token.
    #[serde(default)]
    pub name: Option<String>,
    /// App scopes clients created with this token may request, bounded by the caller.
    #[serde(default)]
    pub allowed_scopes: Vec<String>,
    /// Client types clients created with this token may use.
    pub allowed_client_types: Vec<OAuthClientKind>,
    /// Optional expiry timestamp; defaults to 24 hours from creation.
    #[serde(default)]
    pub expires_at: Option<String>,
    /// Maximum successful registrations; defaults to 10.
    #[serde(default)]
    pub max_uses: Option<i64>,
}

/// Non-secret metadata for a registration token.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct RegistrationTokenInfo {
    /// Token identifier.
    pub id: Uuid,
    /// Owning app.
    pub app_id: Uuid,
    /// Display name.
    pub name: String,
    /// Allowed app scopes.
    pub allowed_scopes: Vec<String>,
    /// Allowed client types.
    pub allowed_client_types: Vec<OAuthClientKind>,
    /// Expiry timestamp.
    pub expires_at: String,
    /// Maximum successful registrations.
    pub max_uses: i64,
    /// Successful registrations so far.
    pub uses_count: i64,
    /// Creation timestamp.
    pub created_at: String,
    /// Last successful use timestamp.
    pub last_used_at: Option<String>,
    /// Revocation timestamp.
    pub revoked_at: Option<String>,
    /// Whether the token has expired.
    pub expired: bool,
}

/// Response returned when a registration token is created.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct CreatedRegistrationToken {
    /// One-time bearer token value.
    pub registration_token: String,
    /// Token metadata.
    pub token: RegistrationTokenInfo,
}

/// Paginated registration token list.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct RegistrationTokenPage {
    /// Tokens in newest-first order.
    pub items: Vec<RegistrationTokenInfo>,
    /// Last token id when another page may exist.
    pub next_cursor: Option<Uuid>,
}

/// Optional revocation options.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct RevokeRegistrationTokenQuery {
    /// Also revoke OAuth clients created with this token.
    #[serde(default)]
    pub revoke_clients: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RevokeRegistrationTokenBody {
    #[serde(default)]
    revoke_clients: bool,
}

/// Response returned when a registration token is revoked.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct RevokedRegistrationToken {
    /// Always true for a successful revocation.
    pub revoked: bool,
    /// Number of OAuth clients revoked with the token.
    pub clients_revoked: u64,
}

/// Request for a tenant to approve a client ID metadata document URL.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ApproveMetadataDocument {
    /// HTTPS URL used as the OAuth `client_id`.
    pub url: String,
    /// App scopes the metadata client may request; defaults to the caller's app scopes.
    #[serde(default)]
    pub allowed_scopes: Option<Vec<String>>,
    /// Client types allowed for this URL; defaults to signing-key and workload clients.
    #[serde(default)]
    pub allowed_client_types: Option<Vec<OAuthClientKind>>,
    /// Optional display name override when the document omits `client_name`.
    #[serde(default)]
    pub name: Option<String>,
}

/// OAuth client metadata request/document (RFC 7591 and client ID metadata document).
#[derive(Debug, Default, Clone, Deserialize)]
struct ClientMetadataDocument {
    client_id: Option<String>,
    client_name: Option<String>,
    #[serde(default)]
    client_type: Option<OAuthClientKind>,
    token_endpoint_auth_method: Option<String>,
    grant_types: Option<Vec<String>>,
    response_types: Option<Vec<String>>,
    #[allow(dead_code)]
    redirect_uris: Option<Vec<String>>,
    scope: Option<String>,
    allowed_scopes: Option<Vec<String>>,
    allowed_algorithms: Option<Vec<String>>,
    jwks_uri: Option<String>,
    jwks: Option<Value>,
    workload_issuer: Option<String>,
    workload_audience: Option<String>,
    workload_subject_patterns: Option<Vec<String>>,
    aws_role_arn: Option<String>,
}

/// RFC 7591/7592 client metadata request. Unknown fields are ignored.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub(crate) struct OAuthClientMetadataRequest {
    /// Client identifier when supplied by a metadata document or update.
    #[serde(default)]
    pub client_id: Option<String>,
    /// Display name.
    #[serde(default)]
    pub client_name: Option<String>,
    /// sap client type (`secret`, `private_key_jwt`, or `workload`).
    #[serde(default)]
    pub client_type: Option<OAuthClientKind>,
    /// `client_secret_basic`, `client_secret_post`, or `private_key_jwt`.
    #[serde(default)]
    pub token_endpoint_auth_method: Option<String>,
    /// Only `client_credentials` is accepted.
    #[serde(default)]
    pub grant_types: Option<Vec<String>>,
    /// Must be empty; browser response types are refused.
    #[serde(default)]
    pub response_types: Option<Vec<String>>,
    /// Ignored because browser redirect flows are not supported.
    #[serde(default)]
    pub redirect_uris: Option<Vec<String>>,
    /// Space-delimited app scopes within the registration token bounds.
    #[serde(default)]
    pub scope: Option<String>,
    /// Asymmetric algorithms permitted for assertions or workload tokens.
    #[serde(default)]
    pub allowed_algorithms: Option<Vec<String>>,
    /// JWKS URL for signing-key or workload clients.
    #[serde(default)]
    pub jwks_uri: Option<String>,
    /// Public JWK Set for a signing-key client.
    #[serde(default)]
    pub jwks: Option<Value>,
    /// Exact workload token issuer.
    #[serde(default)]
    pub workload_issuer: Option<String>,
    /// Exact workload token audience.
    #[serde(default)]
    pub workload_audience: Option<String>,
    /// Workload subject patterns.
    #[serde(default)]
    pub workload_subject_patterns: Option<Vec<String>>,
    /// Exact IAM role ARN for an `aws_role` client.
    #[serde(default)]
    pub aws_role_arn: Option<String>,
}

/// RFC 7591/7592 client metadata response showing what was actually registered.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct OAuthClientRegistrationResponse {
    /// OAuth client identifier (`client_id`).
    pub client_id: String,
    /// Unix timestamp when the client was registered.
    pub client_id_issued_at: i64,
    /// Registered display name.
    pub client_name: String,
    /// sap client authentication type.
    pub client_type: OAuthClientKind,
    /// Token endpoint authentication method.
    pub token_endpoint_auth_method: String,
    /// Registered grant types (always `client_credentials`).
    pub grant_types: Vec<String>,
    /// Registered response types (always empty).
    pub response_types: Vec<String>,
    /// Registered redirect URIs (always empty because browser flows are refused).
    pub redirect_uris: Vec<String>,
    /// Registered space-delimited scopes.
    pub scope: String,
    /// One-time client secret for secret clients.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    /// Secret expiry (`0` means no expiry) for secret clients.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_secret_expires_at: Option<i64>,
    /// RFC 7592 registration access token (returned once on registration).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registration_access_token: Option<String>,
    /// RFC 7592 client configuration URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registration_client_uri: Option<String>,
    /// Allowed assertion/token algorithms.
    pub allowed_algorithms: Vec<String>,
    /// Registered public JWKS document for signing-key clients.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jwks: Option<Value>,
    /// Registered JWKS URL for signing-key or workload clients.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jwks_uri: Option<String>,
    /// Workload token issuer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workload_issuer: Option<String>,
    /// Workload token audience.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workload_audience: Option<String>,
    /// Workload subject patterns.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workload_subject_patterns: Option<Vec<String>>,
    /// Exact IAM role ARN for an `aws_role` client.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aws_role_arn: Option<String>,
    /// Dynamic client expiry timestamp.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

pub(crate) struct RegistrationError {
    status: StatusCode,
    error: &'static str,
    description: String,
    www_authenticate: bool,
    retry_after: bool,
}

impl RegistrationError {
    fn invalid_request(description: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            error: "invalid_request",
            description: description.into(),
            www_authenticate: false,
            retry_after: false,
        }
    }

    fn invalid_client_metadata(description: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            error: "invalid_client_metadata",
            description: description.into(),
            www_authenticate: false,
            retry_after: false,
        }
    }

    fn invalid_token(description: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            error: "invalid_token",
            description: description.into(),
            www_authenticate: true,
            retry_after: false,
        }
    }

    fn temporarily_unavailable(description: impl Into<String>, retry_after: bool) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            error: "temporarily_unavailable",
            description: description.into(),
            www_authenticate: false,
            retry_after,
        }
    }

    fn server_error() -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            error: "server_error",
            description: "registration failed".into(),
            www_authenticate: false,
            retry_after: false,
        }
    }
}

impl IntoResponse for RegistrationError {
    fn into_response(self) -> Response {
        let mut response = (
            self.status,
            Json(json!({
                "error": self.error,
                "error_description": self.description,
            })),
        )
            .into_response();
        no_store(&mut response);
        if self.www_authenticate {
            response.headers_mut().insert(
                WWW_AUTHENTICATE,
                HeaderValue::from_static("Bearer realm=\"sap\""),
            );
        }
        if self.retry_after {
            response
                .headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from_static("60"));
        }
        response
    }
}

fn no_store(response: &mut Response) {
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert(PRAGMA, HeaderValue::from_static("no-cache"));
}

#[allow(clippy::too_many_arguments)]
fn admin_audit_entry(
    tenant_id: TenantId,
    actor_principal_id: PrincipalId,
    actor_key_id: Option<ApiKeyId>,
    reported_actor: Option<String>,
    action: &str,
    target_type: &str,
    target_id: &str,
    before: Value,
    after: Value,
) -> NewAdminAudit {
    NewAdminAudit {
        actor_principal_id,
        actor_key_id,
        reported_actor,
        tenant_id: Some(tenant_id),
        action: action.to_owned(),
        target_type: target_type.to_owned(),
        target_id: target_id.to_owned(),
        details: json!({"before": before, "after": after}),
    }
}

fn token_info(record: OAuthRegistrationTokenRecord) -> RegistrationTokenInfo {
    let allowed_client_types = record
        .allowed_client_types
        .iter()
        .filter_map(|kind| OAuthClientKind::parse(kind))
        .collect();
    RegistrationTokenInfo {
        id: record.id,
        app_id: record.app_id.0,
        name: record.name,
        allowed_scopes: record.allowed_scopes,
        allowed_client_types,
        expires_at: record.expires_at,
        max_uses: record.max_uses,
        uses_count: record.uses_count,
        created_at: record.created_at,
        last_used_at: record.last_used_at,
        revoked_at: record.revoked_at,
        expired: record.expired,
    }
}

fn validate_expiry(value: Option<String>) -> Result<String, ApiError> {
    let now = Utc::now();
    let Some(value) = value else {
        return Ok((now + ChronoDuration::hours(24)).to_rfc3339());
    };
    let parsed = DateTime::parse_from_rfc3339(value.trim())
        .map_err(|_| ApiError::BadRequest("expires_at must be an RFC 3339 timestamp".into()))?
        .with_timezone(&Utc);
    if parsed <= now {
        return Err(ApiError::BadRequest(
            "expires_at must be in the future".into(),
        ));
    }
    if parsed > now + ChronoDuration::days(365) {
        return Err(ApiError::BadRequest(
            "expires_at must be within one year".into(),
        ));
    }
    Ok(parsed.to_rfc3339())
}

fn dynamic_expiry(state: &AppState) -> Option<String> {
    state
        .auth
        .oauth_service()
        .unused_client_ttl_seconds()
        .map(|seconds| (Utc::now() + ChronoDuration::seconds(seconds)).to_rfc3339())
}

#[utoipa::path(
    post,
    path = "/v1/apps/{app_id}/registration-tokens",
    operation_id = "createRegistrationToken",
    tag = "apps",
    summary = "Create an OAuth dynamic registration token for an app",
    params(("app_id" = Uuid, Path)),
    request_body = CreateRegistrationToken,
    responses((status = 200, description = "Successful response", body = CreatedRegistrationToken))
)]
pub(crate) async fn create_registration_token(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
    Json(request): Json<CreateRegistrationToken>,
) -> Result<Json<CreatedRegistrationToken>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::ClientsManage)?;
    let app = require_app(&state, tenant_id, app_id).await?;
    let name = request
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("registration token")
        .to_owned();
    if name.chars().count() > 200 {
        return Err(ApiError::BadRequest(
            "registration token name must contain 1 to 200 characters".into(),
        ));
    }
    let allowed_scopes = validate_scopes(&request.allowed_scopes, Some(&caller.scopes))?;
    let mut allowed_client_types = Vec::new();
    for kind in request.allowed_client_types {
        if !allowed_client_types.contains(&kind) {
            allowed_client_types.push(kind);
        }
    }
    if allowed_client_types.is_empty() {
        return Err(ApiError::BadRequest(
            "allowed_client_types must not be empty".into(),
        ));
    }
    let max_uses = request.max_uses.unwrap_or(10);
    if !(1..=10_000).contains(&max_uses) {
        return Err(ApiError::BadRequest(
            "max_uses must be between 1 and 10000".into(),
        ));
    }
    let expires_at = validate_expiry(request.expires_at)?;
    let token_id = Uuid::now_v7();
    let registration_token = generate_api_key("saprt_");
    let record = state
        .store
        .create_oauth_registration_token(&NewOAuthRegistrationToken {
            id: token_id,
            tenant_id,
            app_id: app.id,
            name,
            token_hash: hash_credential(&registration_token),
            allowed_scopes,
            allowed_client_types: allowed_client_types
                .iter()
                .map(|kind| kind.as_str().to_owned())
                .collect(),
            expires_at,
            max_uses,
            created_by: caller.principal_id,
        })
        .await?;
    state
        .store
        .record_admin_audit(&admin_audit_entry(
            tenant_id,
            caller.principal_id,
            caller.credential_id,
            caller.reported_actor.clone(),
            "registration_token.create",
            "registration_token",
            &token_id.to_string(),
            Value::Null,
            json!({
                "id": token_id,
                "app_id": app.id.0,
                "allowed_scopes": record.allowed_scopes,
                "allowed_client_types": record.allowed_client_types,
                "expires_at": record.expires_at,
                "max_uses": record.max_uses,
            }),
        ))
        .await?;
    Ok(Json(CreatedRegistrationToken {
        registration_token,
        token: token_info(record),
    }))
}

#[utoipa::path(
    get,
    path = "/v1/apps/{app_id}/registration-tokens",
    operation_id = "listRegistrationTokens",
    tag = "apps",
    summary = "List an app's OAuth registration tokens",
    params(("app_id" = Uuid, Path), CursorQuery),
    responses((status = 200, description = "Successful response", body = RegistrationTokenPage))
)]
pub(crate) async fn list_registration_tokens(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
    Query(query): Query<CursorQuery>,
) -> Result<Json<RegistrationTokenPage>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::ClientsManage)?;
    let app = require_app(&state, tenant_id, app_id).await?;
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let records = state
        .store
        .list_oauth_registration_tokens_page(tenant_id, app.id, limit, query.cursor)
        .await?;
    let next_cursor = (records.len() as i64 == limit)
        .then(|| records.last().map(|record| record.id))
        .flatten();
    let items = records.into_iter().map(token_info).collect();
    Ok(Json(RegistrationTokenPage { items, next_cursor }))
}

#[utoipa::path(
    get,
    path = "/v1/apps/{app_id}/registration-tokens/{token_id}",
    operation_id = "getRegistrationToken",
    tag = "apps",
    summary = "Read an app OAuth registration token without its value",
    params(("app_id" = Uuid, Path), ("token_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = RegistrationTokenInfo))
)]
pub(crate) async fn get_registration_token(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path((app_id, token_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<RegistrationTokenInfo>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::ClientsManage)?;
    let app = require_app(&state, tenant_id, app_id).await?;
    let record = state
        .store
        .get_oauth_registration_token(tenant_id, app.id, token_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("registration token not found".into()))?;
    Ok(Json(token_info(record)))
}

#[utoipa::path(
    delete,
    path = "/v1/apps/{app_id}/registration-tokens/{token_id}",
    operation_id = "revokeRegistrationToken",
    tag = "apps",
    summary = "Revoke an app OAuth registration token",
    params(
        ("app_id" = Uuid, Path),
        ("token_id" = Uuid, Path),
        RevokeRegistrationTokenQuery
    ),
    responses((status = 200, description = "Successful response", body = RevokedRegistrationToken))
)]
pub(crate) async fn revoke_registration_token(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path((app_id, token_id)): Path<(Uuid, Uuid)>,
    Query(query): Query<RevokeRegistrationTokenQuery>,
    body: Bytes,
) -> Result<Json<RevokedRegistrationToken>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::ClientsManage)?;
    let app = require_app(&state, tenant_id, app_id).await?;
    let body_revoke = if body.is_empty() {
        false
    } else {
        let parsed: RevokeRegistrationTokenBody = serde_json::from_slice(&body)
            .map_err(|_| ApiError::BadRequest("invalid revocation request body".into()))?;
        parsed.revoke_clients
    };
    let revoke_clients = query.revoke_clients.unwrap_or(false) || body_revoke;
    let clients_revoked = state
        .store
        .revoke_oauth_registration_token(tenant_id, app.id, token_id, revoke_clients)
        .await?
        .ok_or_else(|| ApiError::NotFound("registration token not found".into()))?;
    state
        .store
        .record_admin_audit(&admin_audit_entry(
            tenant_id,
            caller.principal_id,
            caller.credential_id,
            caller.reported_actor.clone(),
            "registration_token.revoke",
            "registration_token",
            &token_id.to_string(),
            Value::Null,
            json!({
                "id": token_id,
                "app_id": app.id.0,
                "revoke_clients": revoke_clients,
                "clients_revoked": clients_revoked,
            }),
        ))
        .await?;
    Ok(Json(RevokedRegistrationToken {
        revoked: true,
        clients_revoked,
    }))
}

fn parse_rfc_jwks(value: &Value) -> Result<Vec<OAuthJwkInput>, String> {
    let keys: Vec<&Value> = if let Some(array) = value.as_array() {
        array.iter().collect()
    } else if let Some(array) = value.get("keys").and_then(Value::as_array) {
        array.iter().collect()
    } else if value.get("kty").is_some() {
        vec![value]
    } else {
        return Err("jwks must be a JWK Set containing a keys array".into());
    };
    if keys.is_empty() || keys.len() > 32 {
        return Err("jwks must contain between 1 and 32 public keys".into());
    }
    let mut result = Vec::with_capacity(keys.len());
    for key in keys {
        if !key.is_object() {
            return Err("jwks entries must be JWK objects".into());
        }
        let kid = key
            .get("kid")
            .and_then(Value::as_str)
            .filter(|kid| !kid.is_empty())
            .ok_or_else(|| "each JWK must include a non-empty kid".to_owned())?;
        let alg = key
            .get("alg")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| match key.get("kty").and_then(Value::as_str)? {
                "RSA" => Some("RS256".to_owned()),
                "EC" => {
                    if key.get("crv").and_then(Value::as_str) == Some("P-384") {
                        Some("ES384".to_owned())
                    } else {
                        Some("ES256".to_owned())
                    }
                }
                "OKP" => Some("EdDSA".to_owned()),
                _ => None,
            })
            .ok_or_else(|| "each JWK must specify alg or a supported kty".to_owned())?;
        result.push(OAuthJwkInput {
            kid: kid.to_owned(),
            alg,
            jwk: key.clone(),
        });
    }
    Ok(result)
}

fn validate_grant_metadata(meta: &ClientMetadataDocument) -> Result<(), String> {
    if let Some(grant_types) = &meta.grant_types {
        if grant_types.is_empty() {
            return Err("grant_types must include client_credentials".into());
        }
        for grant in grant_types {
            if grant != "client_credentials" {
                return Err(format!(
                    "grant_type '{grant}' is not supported; browser redirect, authorization_code, and refresh_token flows are refused; only client_credentials is supported"
                ));
            }
        }
    }
    if meta
        .response_types
        .as_ref()
        .is_some_and(|response_types| !response_types.is_empty())
    {
        return Err(
            "response_types and browser redirect flows are not supported; only client_credentials is supported"
                .into(),
        );
    }
    Ok(())
}

fn resolve_client_type(
    meta: &ClientMetadataDocument,
    default_type: Option<OAuthClientKind>,
) -> Result<OAuthClientKind, String> {
    let method = meta.token_endpoint_auth_method.as_deref();
    let has_workload_rules = meta.workload_issuer.is_some()
        || meta.workload_audience.is_some()
        || meta.workload_subject_patterns.is_some();
    let client_type = if let Some(kind) = meta.client_type {
        kind
    } else if let Some(default_type) = default_type
        && method.is_none()
    {
        default_type
    } else if has_workload_rules {
        OAuthClientKind::Workload
    } else if meta.aws_role_arn.is_some() {
        OAuthClientKind::AwsRole
    } else {
        match method {
            None | Some("client_secret_basic") | Some("client_secret_post") => {
                OAuthClientKind::Secret
            }
            Some("private_key_jwt") => OAuthClientKind::PrivateKeyJwt,
            Some("workload") => OAuthClientKind::Workload,
            Some("aws_role") => OAuthClientKind::AwsRole,
            Some(other) => {
                return Err(format!("unsupported token_endpoint_auth_method: {other}"));
            }
        }
    };
    let valid_method = match client_type {
        OAuthClientKind::Secret => {
            matches!(
                method,
                None | Some("client_secret_basic") | Some("client_secret_post")
            )
        }
        OAuthClientKind::PrivateKeyJwt => matches!(method, None | Some("private_key_jwt")),
        OAuthClientKind::Workload => {
            matches!(method, None | Some("private_key_jwt") | Some("workload"))
        }
        OAuthClientKind::AwsRole => matches!(method, None | Some("aws_role")),
    };
    if !valid_method {
        return Err("token_endpoint_auth_method does not match client_type".into());
    }
    Ok(client_type)
}

fn metadata_scopes(meta: &ClientMetadataDocument) -> Option<Vec<String>> {
    if let Some(scopes) = &meta.allowed_scopes {
        let mut result = Vec::new();
        for scope in scopes {
            if !result.contains(scope) {
                result.push(scope.clone());
            }
        }
        return Some(result);
    }
    meta.scope.as_deref().map(|scope| {
        let mut result = Vec::new();
        for item in scope.split_whitespace() {
            if !result.contains(&item.to_owned()) {
                result.push(item.to_owned());
            }
        }
        result
    })
}

fn prepare_metadata_client(
    meta: &ClientMetadataDocument,
    app_id: AppId,
    client_type: OAuthClientKind,
    allowed_scopes: Vec<String>,
    default_name: &str,
) -> Result<PreparedOAuthClient, String> {
    let name = meta
        .client_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(default_name)
        .to_owned();
    if name.chars().count() > 200 {
        return Err("client_name must contain 1 to 200 characters".into());
    }
    let parsed_jwks = match (client_type, meta.jwks.as_ref()) {
        (OAuthClientKind::PrivateKeyJwt, Some(value)) => Some(parse_rfc_jwks(value)?),
        _ => None,
    };
    let mut allowed_algorithms = meta.allowed_algorithms.clone().unwrap_or_default();
    if allowed_algorithms.is_empty() {
        if let Some(keys) = &parsed_jwks {
            for key in keys {
                if !allowed_algorithms.contains(&key.alg) {
                    allowed_algorithms.push(key.alg.clone());
                }
            }
        }
        if allowed_algorithms.is_empty()
            && !matches!(
                client_type,
                OAuthClientKind::Secret | OAuthClientKind::AwsRole
            )
        {
            allowed_algorithms = sap_domain::SUPPORTED_OAUTH_ALGORITHMS
                .iter()
                .map(|alg| (*alg).to_owned())
                .collect();
        }
    }
    let (
        allowed_algorithms,
        jwks_url,
        jwks,
        workload_issuer,
        workload_audience,
        workload_patterns,
        aws_role_arn,
    ) = match client_type {
        OAuthClientKind::Secret => (Vec::new(), None, Vec::new(), None, None, Vec::new(), None),
        OAuthClientKind::PrivateKeyJwt => (
            allowed_algorithms,
            meta.jwks_uri.clone(),
            parsed_jwks.unwrap_or_default(),
            None,
            None,
            Vec::new(),
            None,
        ),
        OAuthClientKind::Workload => (
            allowed_algorithms,
            meta.jwks_uri.clone(),
            Vec::new(),
            meta.workload_issuer.clone(),
            meta.workload_audience.clone(),
            meta.workload_subject_patterns.clone().unwrap_or_default(),
            None,
        ),
        OAuthClientKind::AwsRole => (
            Vec::new(),
            None,
            Vec::new(),
            None,
            None,
            Vec::new(),
            meta.aws_role_arn.clone(),
        ),
    };
    prepare_oauth_client(
        CreateOAuthClient {
            app_id: app_id.0,
            name,
            client_type,
            allowed_scopes,
            allowed_algorithms,
            jwks_url,
            jwks,
            workload_issuer,
            workload_audience,
            workload_subject_patterns: workload_patterns,
            aws_role_arn,
        },
        None,
    )
    .map_err(|error| match error {
        ApiError::BadRequest(message) | ApiError::Conflict(message) => message,
        ApiError::Forbidden => "client metadata exceeds allowed bounds".into(),
        other => other.to_string(),
    })
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(bearer)
}

fn registration_response(
    record: &OAuthClientRecord,
    secret: Option<String>,
    registration_access_token: Option<String>,
    issuer: &str,
) -> OAuthClientRegistrationResponse {
    let token_endpoint_auth_method = match record.client_type {
        OAuthClientKind::Secret => "client_secret_basic",
        OAuthClientKind::PrivateKeyJwt | OAuthClientKind::Workload => "private_key_jwt",
        OAuthClientKind::AwsRole => "aws_role",
    };
    let registration_client_uri = (registration_access_token.is_some()
        || record.registration_source == OAuthClientRegistrationSource::Rfc7591)
        .then(|| {
            format!(
                "{}/oauth/register/{}",
                issuer.trim_end_matches('/'),
                record.id.0
            )
        });
    let jwks = (!record.keys.is_empty()).then(
        || json!({"keys": record.keys.iter().map(|key| key.jwk.clone()).collect::<Vec<_>>()}),
    );
    let workload_fields = record.client_type == OAuthClientKind::Workload;
    OAuthClientRegistrationResponse {
        client_id: record
            .external_client_id
            .clone()
            .unwrap_or_else(|| record.id.to_string()),
        client_id_issued_at: chrono::DateTime::parse_from_rfc3339(&record.created_at)
            .map_or_else(|_| Utc::now().timestamp(), |created| created.timestamp()),
        client_name: record.name.clone(),
        client_type: record.client_type,
        token_endpoint_auth_method: token_endpoint_auth_method.into(),
        grant_types: vec!["client_credentials".into()],
        response_types: Vec::new(),
        redirect_uris: Vec::new(),
        scope: record.allowed_scopes.join(" "),
        client_secret_expires_at: secret.as_ref().map(|_| 0),
        client_secret: secret,
        registration_access_token,
        registration_client_uri,
        allowed_algorithms: record.allowed_algorithms.clone(),
        jwks,
        jwks_uri: record.jwks_url.clone(),
        workload_issuer: workload_fields
            .then(|| record.workload_issuer.clone())
            .flatten(),
        workload_audience: workload_fields
            .then(|| record.workload_audience.clone())
            .flatten(),
        workload_subject_patterns: workload_fields
            .then(|| record.workload_subject_patterns.clone()),
        aws_role_arn: (record.client_type == OAuthClientKind::AwsRole)
            .then(|| record.aws_role_arn.clone())
            .flatten(),
        expires_at: record.expires_at.clone(),
    }
}

fn registration_json_response<T: Serialize>(
    status: StatusCode,
    value: &T,
) -> Result<Response, RegistrationError> {
    let mut response = (status, Json(value)).into_response();
    no_store(&mut response);
    Ok(response)
}

fn registration_store_error(error: StoreError) -> RegistrationError {
    match error {
        StoreError::QuotaExceeded { dimension, .. } if dimension == "oauth_clients_per_app" => {
            RegistrationError::temporarily_unavailable(
                "maximum OAuth clients per app reached",
                false,
            )
        }
        StoreError::QuotaExceeded { dimension, .. }
            if dimension == "oauth_registrations_per_minute" =>
        {
            RegistrationError::temporarily_unavailable(
                "registration rate limit exceeded for app",
                true,
            )
        }
        StoreError::NotFound(_) | StoreError::Forbidden(_) => RegistrationError::invalid_token(
            "registration token is invalid, expired, revoked, or exhausted",
        ),
        StoreError::Validation(message) | StoreError::Conflict(message) => {
            RegistrationError::invalid_client_metadata(message)
        }
        _ => RegistrationError::server_error(),
    }
}

fn update_store_error(error: StoreError) -> RegistrationError {
    match error {
        StoreError::NotFound(_) | StoreError::Forbidden(_) => {
            RegistrationError::invalid_client_metadata(
                "client metadata exceeds registration token bounds",
            )
        }
        StoreError::Conflict(_) => {
            RegistrationError::invalid_token("client is revoked or not active")
        }
        StoreError::Validation(message) => RegistrationError::invalid_client_metadata(message),
        _ => RegistrationError::server_error(),
    }
}

async fn audit_principal(
    state: &AppState,
    app_id: AppId,
) -> Result<PrincipalId, RegistrationError> {
    state
        .store
        .app_principal(app_id)
        .await
        .map_err(|_| RegistrationError::server_error())?
        .ok_or_else(RegistrationError::server_error)
}

/// `POST /oauth/register` (RFC 7591) with a tenant registration token.
#[utoipa::path(
    post,
    path = "/oauth/register",
    operation_id = "registerOAuthClient",
    tag = "oauth",
    summary = "Register an OAuth client with an RFC 7591 initial access token",
    request_body = OAuthClientMetadataRequest,
    responses(
        (status = 201, description = "Client registered", body = OAuthClientRegistrationResponse),
        (status = 400, description = "Invalid client metadata"),
        (status = 401, description = "Invalid or exhausted registration token"),
        (status = 429, description = "Registration limit reached")
    )
)]
pub(crate) async fn register_oauth_client(
    State(state): State<AppState>,
    request: axum::extract::Request,
) -> Result<Response, RegistrationError> {
    let headers = request.headers().clone();
    let token_value = bearer_token(&headers)
        .ok_or_else(|| RegistrationError::invalid_token("registration token is required"))?;
    let token_hash = hash_credential(token_value);
    let token = state
        .store
        .oauth_registration_token_by_hash(&token_hash)
        .await
        .map_err(|_| RegistrationError::server_error())?
        .ok_or_else(|| RegistrationError::invalid_token("registration token is invalid"))?;
    if token.revoked_at.is_some() || token.expired || token.uses_count >= token.max_uses {
        return Err(RegistrationError::invalid_token(
            "registration token is expired, revoked, or exhausted",
        ));
    }
    let body = to_bytes(request.into_body(), 64 * 1024)
        .await
        .map_err(|_| RegistrationError::invalid_request("registration body is too large"))?;
    let meta: ClientMetadataDocument = serde_json::from_slice(&body).map_err(|_| {
        RegistrationError::invalid_client_metadata("registration body must be a JSON object")
    })?;
    validate_grant_metadata(&meta).map_err(RegistrationError::invalid_client_metadata)?;
    let client_type =
        resolve_client_type(&meta, None).map_err(RegistrationError::invalid_client_metadata)?;
    if !token
        .allowed_client_types
        .contains(&client_type.as_str().to_owned())
    {
        return Err(RegistrationError::invalid_client_metadata(format!(
            "client_type '{}' is not allowed by this registration token",
            client_type.as_str()
        )));
    }
    let allowed_scopes = match metadata_scopes(&meta) {
        Some(scopes) => {
            let app_scopes = app_scopes();
            let mut validated = Vec::new();
            for scope in scopes {
                if !app_scopes.contains(&scope) {
                    return Err(RegistrationError::invalid_client_metadata(format!(
                        "OAuth clients may only use app scopes; invalid scope: {scope}"
                    )));
                }
                if !token.allowed_scopes.contains(&scope) {
                    return Err(RegistrationError::invalid_client_metadata(format!(
                        "scope exceeds registration token: {scope}"
                    )));
                }
                if !validated.contains(&scope) {
                    validated.push(scope);
                }
            }
            validated
        }
        None => token.allowed_scopes.clone(),
    };
    let mut prepared = prepare_metadata_client(
        &meta,
        token.app_id,
        client_type,
        allowed_scopes,
        "Dynamic OAuth client",
    )
    .map_err(RegistrationError::invalid_client_metadata)?;
    let registration_access_token = generate_api_key("sapra_");
    prepared.client.registration_source = OAuthClientRegistrationSource::Rfc7591;
    prepared.client.registration_token_id = Some(token.id);
    prepared.client.registration_access_token_hash =
        Some(hash_credential(&registration_access_token));
    prepared.client.expires_at = dynamic_expiry(&state);
    let secret_value = prepared.secret.as_ref().map(|(_, value, _)| value.clone());
    let record = state
        .store
        .register_oauth_client_with_token(
            &token_hash,
            &prepared.client,
            prepared
                .secret
                .as_ref()
                .map(|(id, _, hash)| (*id, hash.as_slice())),
            &prepared.keys,
            state.auth.oauth_service().registration_limits(),
        )
        .await
        .map_err(registration_store_error)?;
    let actor = match token.created_by_principal_id {
        Some(actor) => actor,
        None => audit_principal(&state, record.app_id).await?,
    };
    state
        .store
        .record_admin_audit(&admin_audit_entry(
            record.tenant_id,
            actor,
            None,
            None,
            "oauth_client.register",
            "oauth_client",
            &record.id.to_string(),
            Value::Null,
            json!({
                "id": record.id.0,
                "app_id": record.app_id.0,
                "registration_source": "rfc7591",
                "registration_token_id": token.id,
                "registration_token_name": token.name,
                "client_type": record.client_type,
                "allowed_scopes": record.allowed_scopes,
            }),
        ))
        .await
        .map_err(|_| RegistrationError::server_error())?;
    let response = registration_response(
        &record,
        secret_value,
        Some(registration_access_token),
        state.auth.oauth_service().issuer(),
    );
    registration_json_response(StatusCode::CREATED, &response)
}

fn parse_registered_client_id(client_id: &str) -> OAuthClientId {
    OAuthClientId(Uuid::parse_str(client_id).unwrap_or(Uuid::nil()))
}

async fn registered_client_for_bearer(
    state: &AppState,
    headers: &HeaderMap,
    client_id: Uuid,
) -> Result<OAuthClientRecord, RegistrationError> {
    let token = bearer_token(headers)
        .ok_or_else(|| RegistrationError::invalid_token("registration access token is required"))?;
    state
        .store
        .oauth_client_by_registration_access_token(
            OAuthClientId(client_id),
            &hash_credential(token),
        )
        .await
        .map_err(|_| RegistrationError::server_error())?
        .ok_or_else(|| RegistrationError::invalid_token("registration access token is invalid"))
}

/// `GET /oauth/register/{client_id}` (RFC 7592 read).
#[utoipa::path(
    get,
    path = "/oauth/register/{client_id}",
    operation_id = "getRegisteredOAuthClient",
    tag = "oauth",
    summary = "Read a dynamically registered OAuth client (RFC 7592)",
    params(("client_id" = Uuid, Path)),
    responses(
        (status = 200, description = "Registered client metadata", body = OAuthClientRegistrationResponse),
        (status = 401, description = "Invalid registration access token")
    )
)]
pub(crate) async fn get_registered_oauth_client(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(client_id): Path<String>,
) -> Result<Response, RegistrationError> {
    let parsed = parse_registered_client_id(&client_id);
    if parsed.0.is_nil() {
        return Err(RegistrationError::invalid_token(
            "registration access token is invalid",
        ));
    }
    let record = registered_client_for_bearer(&state, &headers, parsed.0).await?;
    if record.revoked_at.is_some() || record.expired {
        return Err(RegistrationError::invalid_token(
            "registered client is not active",
        ));
    }
    let response = registration_response(&record, None, None, state.auth.oauth_service().issuer());
    registration_json_response(StatusCode::OK, &response)
}

/// `PUT /oauth/register/{client_id}` (RFC 7592 update).
#[utoipa::path(
    put,
    path = "/oauth/register/{client_id}",
    operation_id = "updateRegisteredOAuthClient",
    tag = "oauth",
    summary = "Update a dynamically registered OAuth client (RFC 7592)",
    params(("client_id" = Uuid, Path)),
    request_body = OAuthClientMetadataRequest,
    responses(
        (status = 200, description = "Updated client metadata", body = OAuthClientRegistrationResponse),
        (status = 400, description = "Invalid client metadata"),
        (status = 401, description = "Invalid registration access token")
    )
)]
pub(crate) async fn update_registered_oauth_client(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(client_id): Path<String>,
    body: Bytes,
) -> Result<Response, RegistrationError> {
    let parsed = parse_registered_client_id(&client_id);
    if parsed.0.is_nil() {
        return Err(RegistrationError::invalid_token(
            "registration access token is invalid",
        ));
    }
    let record = registered_client_for_bearer(&state, &headers, parsed.0).await?;
    if record.revoked_at.is_some() || record.expired {
        return Err(RegistrationError::invalid_token(
            "registered client is not active",
        ));
    }
    let meta: ClientMetadataDocument = serde_json::from_slice(&body).map_err(|_| {
        RegistrationError::invalid_client_metadata("update body must be a JSON object")
    })?;
    validate_grant_metadata(&meta).map_err(RegistrationError::invalid_client_metadata)?;
    let client_type = resolve_client_type(&meta, Some(record.client_type))
        .map_err(RegistrationError::invalid_client_metadata)?;
    if client_type != record.client_type {
        return Err(RegistrationError::invalid_client_metadata(
            "client_type cannot be changed by an update",
        ));
    }
    let token = match record.registration_token_id {
        Some(token_id) => state
            .store
            .get_oauth_registration_token_by_id(token_id)
            .await
            .map_err(|_| RegistrationError::server_error())?
            .ok_or_else(|| {
                RegistrationError::invalid_client_metadata("registration token is missing")
            })?,
        None => {
            return Err(RegistrationError::invalid_client_metadata(
                "client is not an RFC 7591 registration",
            ));
        }
    };
    let allowed_scopes = match metadata_scopes(&meta) {
        Some(scopes) => {
            let app_scopes = app_scopes();
            let mut validated = Vec::new();
            for scope in scopes {
                if !app_scopes.contains(&scope) {
                    return Err(RegistrationError::invalid_client_metadata(format!(
                        "OAuth clients may only use app scopes; invalid scope: {scope}"
                    )));
                }
                if !token.allowed_scopes.contains(&scope) {
                    return Err(RegistrationError::invalid_client_metadata(format!(
                        "scope exceeds registration token: {scope}"
                    )));
                }
                if !validated.contains(&scope) {
                    validated.push(scope);
                }
            }
            validated
        }
        None => record.allowed_scopes.clone(),
    };
    let prepared = prepare_metadata_client(
        &meta,
        record.app_id,
        client_type,
        allowed_scopes,
        &record.name.clone(),
    )
    .map_err(RegistrationError::invalid_client_metadata)?;
    let update = OAuthClientUpdate {
        name: prepared.client.name,
        allowed_scopes: prepared.client.allowed_scopes,
        allowed_algorithms: prepared.client.allowed_algorithms,
        jwks_url: prepared.client.jwks_url,
        workload_issuer: prepared.client.workload_issuer,
        workload_audience: prepared.client.workload_audience,
        workload_subject_patterns: prepared.client.workload_subject_patterns,
        aws_role_arn: prepared.client.aws_role_arn,
        keys: prepared.keys,
    };
    let updated = state
        .store
        .update_registered_oauth_client(parsed, &update)
        .await
        .map_err(update_store_error)?
        .ok_or_else(|| RegistrationError::invalid_token("registered client not found"))?;
    let actor = match token.created_by_principal_id {
        Some(actor) => actor,
        None => audit_principal(&state, updated.app_id).await?,
    };
    state
        .store
        .record_admin_audit(&admin_audit_entry(
            updated.tenant_id,
            actor,
            None,
            None,
            "oauth_client.update",
            "oauth_client",
            &updated.id.to_string(),
            json!({
                "id": record.id.0,
                "app_id": record.app_id.0,
                "client_type": record.client_type,
                "allowed_scopes": record.allowed_scopes,
            }),
            json!({
                "id": updated.id.0,
                "app_id": updated.app_id.0,
                "registration_source": "rfc7591",
                "registration_token_id": token.id,
                "registration_token_name": token.name,
                "client_type": updated.client_type,
                "allowed_scopes": updated.allowed_scopes,
            }),
        ))
        .await
        .map_err(|_| RegistrationError::server_error())?;
    let response = registration_response(&updated, None, None, state.auth.oauth_service().issuer());
    registration_json_response(StatusCode::OK, &response)
}

/// `DELETE /oauth/register/{client_id}` (RFC 7592 delete).
#[utoipa::path(
    delete,
    path = "/oauth/register/{client_id}",
    operation_id = "deleteRegisteredOAuthClient",
    tag = "oauth",
    summary = "Revoke a dynamically registered OAuth client (RFC 7592)",
    params(("client_id" = Uuid, Path)),
    responses(
        (status = 204, description = "Client revoked"),
        (status = 401, description = "Invalid registration access token")
    )
)]
pub(crate) async fn delete_registered_oauth_client(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(client_id): Path<String>,
) -> Result<Response, RegistrationError> {
    let parsed = parse_registered_client_id(&client_id);
    if parsed.0.is_nil() {
        return Err(RegistrationError::invalid_token(
            "registration access token is invalid",
        ));
    }
    let record = registered_client_for_bearer(&state, &headers, parsed.0).await?;
    if record.revoked_at.is_none() {
        state
            .store
            .revoke_oauth_client(parsed)
            .await
            .map_err(|_| RegistrationError::server_error())?;
        if let Some(token_id) = record.registration_token_id {
            let actor = match state
                .store
                .get_oauth_registration_token_by_id(token_id)
                .await
                .ok()
                .flatten()
                .and_then(|token| token.created_by_principal_id)
            {
                Some(actor) => actor,
                None => audit_principal(&state, record.app_id).await?,
            };
            state
                .store
                .record_admin_audit(&admin_audit_entry(
                    record.tenant_id,
                    actor,
                    None,
                    None,
                    "oauth_client.revoke",
                    "oauth_client",
                    &record.id.to_string(),
                    json!({
                        "id": record.id.0,
                        "app_id": record.app_id.0,
                        "client_type": record.client_type,
                        "allowed_scopes": record.allowed_scopes,
                    }),
                    json!({
                        "id": record.id.0,
                        "app_id": record.app_id.0,
                        "revoked": true,
                        "registration_source": "rfc7591",
                        "registration_token_id": token_id,
                    }),
                ))
                .await
                .map_err(|_| RegistrationError::server_error())?;
        }
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    no_store(&mut response);
    Ok(response)
}

/// Tenant approval of a client ID metadata document URL.
#[utoipa::path(
    post,
    path = "/v1/apps/{app_id}/oauth-client-metadata",
    operation_id = "approveClientMetadataDocument",
    tag = "apps",
    summary = "Approve a client ID metadata document URL for an app",
    params(("app_id" = Uuid, Path)),
    request_body = ApproveMetadataDocument,
    responses((status = 200, description = "Successful response", body = OAuthClientInfo))
)]
pub(crate) async fn approve_client_metadata_document(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
    Json(request): Json<ApproveMetadataDocument>,
) -> Result<Json<OAuthClientInfo>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::ClientsManage)?;
    let app = require_app(&state, tenant_id, app_id).await?;
    let service = state.auth.oauth_service();
    if !service.client_metadata_enabled() {
        return Err(ApiError::BadRequest(
            "client ID metadata documents are disabled".into(),
        ));
    }
    crate::oauth::validate_configured_key_url(&request.url)
        .map_err(|error| ApiError::BadRequest(error.replace("key URL", "metadata URL")))?;
    let document = service
        .fetch_client_metadata(&request.url)
        .await
        .map_err(ApiError::BadRequest)?;
    let meta: ClientMetadataDocument = serde_json::from_value(document).map_err(|_| {
        ApiError::BadRequest("metadata document is not valid client metadata".into())
    })?;
    if let Some(client_id) = &meta.client_id
        && client_id != &request.url
    {
        return Err(ApiError::BadRequest(
            "metadata document client_id does not match its URL".into(),
        ));
    }
    validate_grant_metadata(&meta).map_err(ApiError::BadRequest)?;
    let client_type = resolve_client_type(&meta, None).map_err(ApiError::BadRequest)?;
    if client_type == OAuthClientKind::Secret {
        return Err(ApiError::BadRequest(
            "client ID metadata document clients cannot use a shared secret".into(),
        ));
    }
    let requested_types = match request.allowed_client_types {
        Some(types) if types.is_empty() => {
            return Err(ApiError::BadRequest(
                "allowed_client_types must not be empty".into(),
            ));
        }
        Some(types) => types,
        None => vec![OAuthClientKind::PrivateKeyJwt, OAuthClientKind::Workload],
    };
    let mut allowed_types = Vec::new();
    for kind in requested_types {
        if !allowed_types.contains(&kind) {
            allowed_types.push(kind);
        }
    }
    if !allowed_types.contains(&client_type) {
        return Err(ApiError::BadRequest(format!(
            "client type '{}' is not allowed for this metadata URL",
            client_type.as_str()
        )));
    }
    let app_scope_set = app_scopes();
    let caller_app_scopes: HashSet<String> = app_scope_set
        .iter()
        .filter(|scope| caller.scopes.contains(*scope))
        .cloned()
        .collect();
    let allowed_scopes = match request.allowed_scopes {
        Some(scopes) if scopes.is_empty() => {
            return Err(ApiError::BadRequest(
                "allowed_scopes must not be empty".into(),
            ));
        }
        Some(scopes) => validate_scopes(&scopes, Some(&caller.scopes))?,
        None => {
            let mut scopes: Vec<String> = caller_app_scopes.into_iter().collect();
            scopes.sort();
            scopes
        }
    };
    let registered_scopes = match metadata_scopes(&meta) {
        Some(document_scopes) => allowed_scopes
            .iter()
            .filter(|scope| document_scopes.contains(scope))
            .cloned()
            .collect(),
        None => allowed_scopes,
    };
    let mut prepared = prepare_metadata_client(
        &meta,
        app.id,
        client_type,
        registered_scopes,
        request.name.as_deref().unwrap_or("Metadata client"),
    )
    .map_err(ApiError::BadRequest)?;
    if prepared.secret.is_some() {
        return Err(ApiError::BadRequest(
            "client ID metadata document clients cannot use a shared secret".into(),
        ));
    }
    prepared.client.registration_source = OAuthClientRegistrationSource::MetadataDocument;
    prepared.client.external_client_id = Some(request.url.clone());
    prepared.client.expires_at = dynamic_expiry(&state);
    let record = state
        .store
        .create_oauth_client(&prepared.client, None, &prepared.keys)
        .await?;
    state
        .store
        .record_admin_audit(&admin_audit_entry(
            tenant_id,
            caller.principal_id,
            caller.credential_id,
            caller.reported_actor.clone(),
            "oauth_client.metadata_approve",
            "oauth_client",
            &record.id.to_string(),
            Value::Null,
            json!({
                "id": record.id.0,
                "app_id": app.id.0,
                "metadata_document_url": request.url,
                "client_type": record.client_type,
                "allowed_scopes": record.allowed_scopes,
            }),
        ))
        .await?;
    Ok(Json(client_info(record)))
}
