//! Tenant-management public API for apps, credentials, limits, and history.

use std::collections::{HashMap, HashSet};

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use sap_domain::{ApiKeyId, AppId, OAuthClientId, OAuthClientKind, PrincipalId, TenantId};
use sap_store::{
    AdminAuditEvent, ApiKeyMetadata, AppDeletionImpact as StoreAppDeletionImpact, NewAdminAudit,
    NewOAuthClientKey, OAuthClientRecord, StoreError, TenantAppRecord, TenantQuotaPolicyRecord,
    TenantQuotaUsageRecord,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{Action, AuthCaller, app_scopes, generate_api_key, hash_credential};
use crate::oauth_admin::{
    CreateOAuthClient, CreatedOAuthClient, OAuthClientInfo, OAuthJwkInput, PreparedOAuthClient,
    RevokedOAuthClient, RotateOAuthClient, RotatedOAuthClient, client_info, key_info,
    prepare_oauth_client,
};
use crate::wire::{CreateAppKey, CreatedKey, RevokedKey, RotateKey};

/// Request to create an app for the caller's tenant.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateManagedApp {
    /// Display name, unique within the tenant.
    pub name: String,
}

/// Request to conditionally rename an app.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateManagedApp {
    /// New display name, unique within the tenant.
    pub name: String,
    /// Version returned by the latest read; stale versions return 409.
    pub expected_version: i64,
}

/// Request to delete an app with explicit confirmation.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeleteManagedApp {
    /// Must exactly match the app identifier being deleted.
    pub confirm: String,
}

/// App metadata visible to its tenant.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct ManagedAppInfo {
    /// App identifier.
    pub id: Uuid,
    /// Owning tenant.
    pub tenant_id: Uuid,
    /// Display name.
    pub name: String,
    /// App principal that owns app credentials.
    pub principal_id: Uuid,
    /// Monotonic version for conditional updates.
    pub version: i64,
    /// Creation timestamp.
    pub created_at: String,
    /// Last update timestamp.
    pub updated_at: String,
}

/// Paginated app list.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct ManagedAppList {
    /// Apps in newest-first order.
    pub items: Vec<ManagedAppInfo>,
    /// Last app id when another page may exist.
    pub next_cursor: Option<Uuid>,
}

/// Summary of everything an app deletion removes.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct AppDeletionImpact {
    /// App identifier.
    pub app_id: Uuid,
    /// App display name.
    pub app_name: String,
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
    /// Number of speakers.
    pub speakers: i64,
    /// Number of conversations.
    pub conversations: i64,
    /// Number of TTS requests.
    pub tts_requests: i64,
    /// Number of API keys revoked.
    pub api_keys: i64,
    /// Number of OAuth clients revoked.
    pub oauth_clients: i64,
    /// Number of allowed storage destinations removed.
    pub destinations: i64,
    /// Number of allowed speaker sources removed.
    pub speaker_sources: i64,
    /// Number of delegated resource grants removed.
    pub resource_grants: i64,
    /// Number of webhook endpoints removed.
    pub webhook_endpoints: i64,
    /// Number of app and user quota policies removed.
    pub quota_policies: i64,
}

/// Response returned when an app is deleted.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct DeletedManagedApp {
    /// Always true for a successful deletion.
    pub deleted: bool,
    /// What was removed with the app.
    pub impact: AppDeletionImpact,
}

/// Non-secret metadata for an app API key.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct ManagedApiKeyInfo {
    /// API key identifier.
    pub id: Uuid,
    /// App principal that owns the key.
    pub principal_id: Uuid,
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

/// Paginated app API key list.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct ManagedApiKeyList {
    /// Keys in newest-first order.
    pub items: Vec<ManagedApiKeyInfo>,
    /// Last key id when another page may exist.
    pub next_cursor: Option<Uuid>,
}

/// Request to create an OAuth client for an app.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateManagedOAuthClient {
    /// Display name.
    pub name: String,
    /// `secret`, `private_key_jwt`, or `workload`.
    pub client_type: OAuthClientKind,
    /// App scopes the client may request, bounded by the tenant credential.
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

/// Paginated OAuth client list.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct OAuthClientPage {
    /// Clients in newest-first order.
    pub items: Vec<OAuthClientInfo>,
    /// Last client id when another page may exist.
    pub next_cursor: Option<Uuid>,
}

/// Paginated allowed names (storage destinations or speaker sources).
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct AllowedNamePage {
    /// Allowed names in ascending order.
    pub items: Vec<String>,
    /// Last name when another page may exist.
    pub next_cursor: Option<String>,
}

/// One dimension's configured limit and current use for a scope.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct LimitStatus {
    /// `tenant`, `app`, or `user`.
    pub scope_kind: String,
    /// Scope identifier.
    pub scope_id: String,
    /// Quota dimension.
    pub dimension: String,
    /// Configured limit at this scope; absent when the scope has no override.
    pub limit_value: Option<i64>,
    /// Settled usage in the current window.
    pub used: i64,
    /// Reserved but unsettled usage in the current window.
    pub reserved: i64,
    /// Current window start timestamp, when usage has been recorded.
    pub window_start: Option<String>,
}

/// Tenant limits and optional app/user limit views with current use.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct LimitsView {
    /// Tenant-scope limits and usage.
    pub tenant: Vec<LimitStatus>,
    /// App-scope limits and usage when `app_id` was supplied.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<Vec<LimitStatus>>,
    /// User-scope limits and usage when `app_id` and `user_ref` were supplied.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<Vec<LimitStatus>>,
}

/// Request to set an app or user limit within the tenant bound.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateAppLimit {
    /// App-local user reference for a user limit; omit for an app limit.
    #[serde(default)]
    pub user_ref: Option<String>,
    /// Quota dimension.
    pub dimension: String,
    /// New limit; `-1` is allowed only when the tenant bound is unlimited.
    pub limit_value: i64,
    /// Optional previous value; a mismatch returns 409.
    #[serde(default)]
    pub expected_limit_value: Option<i64>,
}

/// Response after setting an app or user limit.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct LimitUpdated {
    /// `app` or `user`.
    pub scope_kind: String,
    /// Scope identifier.
    pub scope_id: String,
    /// Quota dimension.
    pub dimension: String,
    /// New limit value.
    pub limit_value: i64,
    /// Previous override value, when one existed.
    pub previous_limit_value: Option<i64>,
}

/// One management audit event.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct ManagementEvent {
    /// Audit row identifier, used as the pagination cursor.
    pub id: i64,
    /// Principal that performed the action, when known.
    pub actor_principal_id: Option<Uuid>,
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

/// Paginated tenant management history.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct ManagementHistoryPage {
    /// Events in newest-first order.
    pub items: Vec<ManagementEvent>,
    /// Last event id when another page may exist.
    pub next_cursor: Option<i64>,
}

/// Cursor pagination query for UUID-keyed lists.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct CursorQuery {
    /// Maximum items to return (1-100).
    #[serde(default)]
    pub limit: Option<i64>,
    /// Cursor from the previous page's `next_cursor`.
    #[serde(default)]
    pub cursor: Option<Uuid>,
}

/// Cursor pagination query for name-keyed lists.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct NameCursorQuery {
    /// Maximum items to return (1-100).
    #[serde(default)]
    pub limit: Option<i64>,
    /// Cursor from the previous page's `next_cursor`.
    #[serde(default)]
    pub cursor: Option<String>,
}

/// Cursor pagination query for audit history.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct AuditCursorQuery {
    /// Maximum items to return (1-100).
    #[serde(default)]
    pub limit: Option<i64>,
    /// Cursor from the previous page's `next_cursor`.
    #[serde(default)]
    pub cursor: Option<i64>,
}

/// Filters for reading limits and current use.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct LimitsQuery {
    /// Include an app's limits and current use.
    #[serde(default)]
    pub app_id: Option<Uuid>,
    /// Include a user's limits and current use (requires `app_id`).
    #[serde(default)]
    pub user_ref: Option<String>,
}

fn app_info(record: TenantAppRecord) -> ManagedAppInfo {
    ManagedAppInfo {
        id: record.id.0,
        tenant_id: record.tenant_id.0,
        name: record.name,
        principal_id: record.principal_id.0,
        version: record.version,
        created_at: record.created_at,
        updated_at: record.updated_at,
    }
}

fn impact_info(app_id: Uuid, app_name: &str, impact: StoreAppDeletionImpact) -> AppDeletionImpact {
    AppDeletionImpact {
        app_id,
        app_name: app_name.to_owned(),
        audio_objects: impact.audio_objects,
        session_chunks: impact.session_chunks,
        recordings: impact.recordings,
        transcripts: impact.transcripts,
        sessions: impact.sessions,
        jobs: impact.jobs,
        speakers: impact.speakers,
        conversations: impact.conversations,
        tts_requests: impact.tts_requests,
        api_keys: impact.api_keys,
        oauth_clients: impact.oauth_clients,
        destinations: impact.destinations,
        speaker_sources: impact.speaker_sources,
        resource_grants: impact.resource_grants,
        webhook_endpoints: impact.webhook_endpoints,
        quota_policies: impact.quota_policies,
    }
}

fn key_metadata(meta: ApiKeyMetadata) -> ManagedApiKeyInfo {
    ManagedApiKeyInfo {
        id: meta.id.0,
        principal_id: meta.principal_id.0,
        role: meta.role,
        scopes: meta.scopes,
        expires_at: meta.expires_at,
        revoked_at: meta.revoked_at,
        created_at: meta.created_at,
        last_used_at: meta.last_used_at,
    }
}

fn audit_event(event: AdminAuditEvent) -> ManagementEvent {
    ManagementEvent {
        id: event.id,
        actor_principal_id: event.actor_principal_id.map(|id| id.0),
        action: event.action,
        target_type: event.target_type,
        target_id: event.target_id,
        details: event.details,
        created_at: event.created_at,
    }
}

pub(crate) async fn require_app(
    state: &AppState,
    tenant_id: TenantId,
    app_id: Uuid,
) -> Result<TenantAppRecord, ApiError> {
    state
        .store
        .get_tenant_app(tenant_id, AppId(app_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("app not found".into()))
}

#[derive(Clone)]
struct AuditActor {
    principal_id: PrincipalId,
    credential_id: Option<ApiKeyId>,
    reported_actor: Option<String>,
}

impl AuditActor {
    fn from_caller(caller: &crate::auth::Caller) -> Self {
        Self {
            principal_id: caller.principal_id,
            credential_id: caller.credential_id,
            reported_actor: caller.reported_actor.clone(),
        }
    }
}

fn audit_entry(
    tenant_id: TenantId,
    actor: &AuditActor,
    action: &str,
    target_type: &str,
    target_id: &str,
    before: Value,
    after: Value,
) -> NewAdminAudit {
    NewAdminAudit {
        actor_principal_id: actor.principal_id,
        actor_key_id: actor.credential_id,
        reported_actor: actor.reported_actor.clone(),
        tenant_id: Some(tenant_id),
        action: action.to_owned(),
        target_type: target_type.to_owned(),
        target_id: target_id.to_owned(),
        details: json!({"before": before, "after": after}),
    }
}

#[allow(clippy::too_many_arguments)]
async fn audit_tenant_change(
    state: &AppState,
    caller: &crate::auth::Caller,
    tenant_id: TenantId,
    action: &str,
    target_type: &str,
    target_id: &str,
    before: Value,
    after: Value,
) -> Result<(), ApiError> {
    let actor = AuditActor::from_caller(caller);
    state
        .store
        .record_admin_audit(&audit_entry(
            tenant_id,
            &actor,
            action,
            target_type,
            target_id,
            before,
            after,
        ))
        .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn audit_tenant_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant_id: TenantId,
    actor: &AuditActor,
    action: &str,
    target_type: &str,
    target_id: &str,
    before: Value,
    after: Value,
) -> Result<(), StoreError> {
    sap_store::record_admin_audit_tx(
        tx,
        &audit_entry(
            tenant_id,
            actor,
            action,
            target_type,
            target_id,
            before,
            after,
        ),
    )
    .await
}

fn client_audit_summary(record: &OAuthClientRecord) -> Value {
    json!({
        "id": record.id.0,
        "app_id": record.app_id.0,
        "client_type": record.client_type,
        "allowed_scopes": record.allowed_scopes,
        "aws_role_arn": record.aws_role_arn,
    })
}

fn idempotency_metadata(
    headers: &HeaderMap,
    body: &[u8],
    path: &str,
) -> Result<(Option<String>, Vec<u8>), ApiError> {
    let key =
        crate::idempotency::key(headers).map_err(|message| ApiError::BadRequest(message.into()))?;
    Ok((key, crate::idempotency::fingerprint_path(path, body)))
}

fn parse_body<T: serde::de::DeserializeOwned>(
    headers: &HeaderMap,
    body: &[u8],
) -> Result<T, ApiError> {
    crate::idempotency::parse_json(headers, body)
        .map_err(|message| ApiError::BadRequest(message.into()))
}

fn encode_response<T: Serialize>(value: &T) -> Result<(u16, Vec<u8>), StoreError> {
    Ok((
        200,
        serde_json::to_vec(value).map_err(|error| StoreError::InvalidData(error.to_string()))?,
    ))
}

fn validate_tenant_key_request(
    role: &str,
    scopes: &[String],
    caller_scopes: &HashSet<String>,
) -> Result<Vec<String>, ApiError> {
    if !matches!(role, "member" | "viewer") {
        return Err(ApiError::BadRequest(
            "app key role must be member or viewer".into(),
        ));
    }
    let allowed_app_scopes = app_scopes();
    let mut validated = Vec::new();
    for scope in scopes {
        if !allowed_app_scopes.contains(scope) {
            return Err(ApiError::BadRequest(format!(
                "app keys may only use app scopes; invalid scope: {scope}"
            )));
        }
        if !caller_scopes.contains(scope) {
            return Err(ApiError::Forbidden);
        }
        if !validated.contains(scope) {
            validated.push(scope.clone());
        }
    }
    if role == "viewer" && !validated.is_empty() {
        return Err(ApiError::BadRequest(
            "viewer keys do not take scopes".into(),
        ));
    }
    Ok(validated)
}

async fn create_app_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant_id: TenantId,
    actor: &AuditActor,
    app_id: AppId,
    name: &str,
) -> Result<ManagedAppInfo, StoreError> {
    let app = sap_store::create_tenant_app_tx(tx, app_id, tenant_id, name).await?;
    let info = app_info(app);
    let after = json!({
        "id": info.id,
        "name": info.name,
        "principal_id": info.principal_id,
        "version": info.version,
    });
    audit_tenant_tx(
        tx,
        tenant_id,
        actor,
        "app.create",
        "app",
        &app_id.to_string(),
        Value::Null,
        after,
    )
    .await?;
    Ok(info)
}

#[allow(clippy::too_many_arguments)]
async fn create_key_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant_id: TenantId,
    actor: &AuditActor,
    app_id: AppId,
    role: &str,
    scopes: &[String],
    expires_at: Option<&str>,
) -> Result<CreatedKey, StoreError> {
    let key_id = ApiKeyId::new();
    let secret = generate_api_key("sapk_");
    sap_store::create_app_api_key_tx(
        tx,
        app_id,
        key_id,
        &hash_credential(&secret),
        role,
        scopes,
        expires_at,
    )
    .await?;
    let after = json!({
        "id": key_id.0,
        "app_id": app_id.0,
        "role": role,
        "scopes": scopes,
        "expires_at": expires_at,
    });
    audit_tenant_tx(
        tx,
        tenant_id,
        actor,
        "key.create",
        "api_key",
        &key_id.to_string(),
        Value::Null,
        after,
    )
    .await?;
    Ok(CreatedKey {
        id: key_id.0,
        key: secret,
    })
}

async fn create_client_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant_id: TenantId,
    actor: &AuditActor,
    new_client: &sap_store::NewOAuthClient,
    secret: Option<(Uuid, String, Vec<u8>)>,
    keys: &[NewOAuthClientKey],
) -> Result<CreatedOAuthClient, StoreError> {
    let record = sap_store::create_oauth_client_tx(
        tx,
        new_client,
        secret
            .as_ref()
            .map(|(secret_id, _, hash)| (*secret_id, hash.as_slice())),
        keys,
    )
    .await?;
    let after = client_audit_summary(&record);
    audit_tenant_tx(
        tx,
        tenant_id,
        actor,
        "oauth_client.create",
        "oauth_client",
        &new_client.id.to_string(),
        Value::Null,
        after,
    )
    .await?;
    Ok(CreatedOAuthClient {
        client: client_info(record),
        secret: secret.map(|(_, value, _)| value),
    })
}

#[utoipa::path(
    get,
    path = "/v1/apps",
    operation_id = "listApps",
    tag = "apps",
    summary = "List the tenant's apps",
    params(CursorQuery),
    responses((status = 200, description = "Successful response", body = ManagedAppList))
)]
pub(crate) async fn list_apps(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<CursorQuery>,
) -> Result<Json<ManagedAppList>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::AppsManage)?;
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let records = state
        .store
        .list_tenant_apps(tenant_id, limit, query.cursor.map(AppId))
        .await?;
    let next_cursor = (records.len() as i64 == limit)
        .then(|| records.last().map(|record| record.id.0))
        .flatten();
    let items = records.into_iter().map(app_info).collect();
    Ok(Json(ManagedAppList { items, next_cursor }))
}

#[utoipa::path(
    post,
    path = "/v1/apps",
    operation_id = "createApp",
    tag = "apps",
    summary = "Create an app for the tenant",
    params(crate::wire::IdempotencyKeyHeader),
    request_body = CreateManagedApp,
    responses((status = 200, description = "Successful response", body = ManagedAppInfo))
)]
pub(crate) async fn create_app(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::AppsManage)?;
    let (key, fingerprint) = idempotency_metadata(&headers, &body, "/v1/apps")?;
    if let Some(key) = key.as_deref() {
        state
            .store
            .check_tenant_idempotent_conflict(tenant_id, "tenant.app.create", key, &fingerprint)
            .await?;
    }
    let request: CreateManagedApp = parse_body(&headers, &body)?;
    let app_id = AppId::new();
    let actor = AuditActor::from_caller(&caller);
    let Some(key) = key else {
        let mut tx = state.store.pool().begin().await.map_err(StoreError::from)?;
        let info = create_app_tx(&mut tx, tenant_id, &actor, app_id, &request.name).await?;
        tx.commit().await.map_err(StoreError::from)?;
        return Ok(Json(info).into_response());
    };
    let result = state
        .store
        .idempotent_tenant(tenant_id, "tenant.app.create", &key, &fingerprint, |tx| {
            Box::pin(async move {
                let info = create_app_tx(tx, tenant_id, &actor, app_id, &request.name).await?;
                encode_response(&info)
            })
        })
        .await?;
    crate::idempotency::json_response(result.status, result.body)
}

#[utoipa::path(
    get,
    path = "/v1/apps/{app_id}",
    operation_id = "getApp",
    tag = "apps",
    summary = "Read one of the tenant's apps",
    params(("app_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = ManagedAppInfo))
)]
pub(crate) async fn get_app(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
) -> Result<Json<ManagedAppInfo>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::AppsManage)?;
    let app = require_app(&state, tenant_id, app_id).await?;
    Ok(Json(app_info(app)))
}

#[utoipa::path(
    patch,
    path = "/v1/apps/{app_id}",
    operation_id = "updateApp",
    tag = "apps",
    summary = "Rename an app using conditional version matching",
    params(("app_id" = Uuid, Path)),
    request_body = UpdateManagedApp,
    responses(
        (status = 200, description = "Successful response", body = ManagedAppInfo),
        (status = 409, description = "Version conflict")
    )
)]
pub(crate) async fn update_app(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
    Json(request): Json<UpdateManagedApp>,
) -> Result<Json<ManagedAppInfo>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::AppsManage)?;
    let before = require_app(&state, tenant_id, app_id).await?;
    let updated = state
        .store
        .update_tenant_app(
            tenant_id,
            AppId(app_id),
            &request.name,
            request.expected_version,
        )
        .await?;
    let after = app_info(updated);
    audit_tenant_change(
        &state,
        &caller,
        tenant_id,
        "app.update",
        "app",
        &app_id.to_string(),
        serde_json::to_value(app_info(before)).unwrap_or(Value::Null),
        serde_json::to_value(&after).unwrap_or(Value::Null),
    )
    .await?;
    Ok(Json(after))
}

#[utoipa::path(
    get,
    path = "/v1/apps/{app_id}/deletion-impact",
    operation_id = "getAppDeletionImpact",
    tag = "apps",
    summary = "Explain what deleting an app removes",
    params(("app_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = AppDeletionImpact))
)]
pub(crate) async fn get_app_deletion_impact(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
) -> Result<Json<AppDeletionImpact>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::AppsManage)?;
    let app = require_app(&state, tenant_id, app_id).await?;
    let impact = state
        .store
        .app_deletion_impact(tenant_id, app.id)
        .await?
        .ok_or_else(|| ApiError::NotFound("app not found".into()))?;
    Ok(Json(impact_info(app_id, &app.name, impact)))
}

#[utoipa::path(
    delete,
    path = "/v1/apps/{app_id}",
    operation_id = "deleteApp",
    tag = "apps",
    summary = "Delete an app and its content after explicit confirmation",
    params(("app_id" = Uuid, Path)),
    request_body = DeleteManagedApp,
    responses(
        (status = 200, description = "Successful response", body = DeletedManagedApp),
        (status = 409, description = "Content changed during deletion")
    )
)]
pub(crate) async fn delete_app(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
    Json(request): Json<DeleteManagedApp>,
) -> Result<Json<DeletedManagedApp>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::AppsManage)?;
    let app = require_app(&state, tenant_id, app_id).await?;
    if request.confirm != app_id.to_string() {
        let impact = state
            .store
            .app_deletion_impact(tenant_id, app.id)
            .await?
            .ok_or_else(|| ApiError::NotFound("app not found".into()))?;
        return Err(ApiError::BadRequest(format!(
            "confirm must equal app_id; deletion removes {} audio objects, {} recordings, \
             {} transcripts, {} sessions, {} speakers, {} conversations, {} API keys, \
             {} OAuth clients, {} destinations, {} speaker sources, and related rows",
            impact.audio_objects,
            impact.recordings,
            impact.transcripts,
            impact.sessions,
            impact.speakers,
            impact.conversations,
            impact.api_keys,
            impact.oauth_clients,
            impact.destinations,
            impact.speaker_sources
        )));
    }
    let mut last_impact = None;
    for _ in 0..3 {
        let plan = state
            .store
            .begin_app_deletion(tenant_id, app.id)
            .await?
            .ok_or_else(|| ApiError::NotFound("app not found".into()))?;
        let keys = plan.keys();
        for (destination, key) in &keys {
            let store = state.audio_stores.get(destination).ok_or_else(|| {
                ApiError::Unavailable(format!(
                    "audio destination '{destination}' is not configured; retry deletion after configuring it"
                ))
            })?;
            match store.delete(key).await {
                Ok(()) | Err(sap_audio_store::AudioStoreError::NotFound(_)) => {}
                Err(error) => {
                    return Err(ApiError::Unavailable(format!(
                        "failed to delete app audio object '{key}': {error}"
                    )));
                }
            }
        }
        match state
            .store
            .finish_app_deletion(tenant_id, app.id, &keys)
            .await
        {
            Ok(impact) => {
                last_impact = Some(impact);
                break;
            }
            Err(StoreError::Conflict(_)) => continue,
            Err(error) => return Err(error.into()),
        }
    }
    let impact = last_impact
        .ok_or_else(|| ApiError::Conflict("app content changed during deletion; retry".into()))?;
    crate::recording_credentials::close_app(
        app.id,
        crate::recording_credentials::CloseReason::CredentialRevoked,
    );
    let before = app_info(app);
    let impact = impact_info(app_id, &before.name, impact);
    audit_tenant_change(
        &state,
        &caller,
        tenant_id,
        "app.delete",
        "app",
        &app_id.to_string(),
        serde_json::to_value(&before).unwrap_or(Value::Null),
        json!({"deleted": true, "impact": impact.clone()}),
    )
    .await?;
    Ok(Json(DeletedManagedApp {
        deleted: true,
        impact,
    }))
}

#[utoipa::path(
    get,
    path = "/v1/apps/{app_id}/keys",
    operation_id = "listAppKeys",
    tag = "apps",
    summary = "List an app's API keys",
    params(("app_id" = Uuid, Path), CursorQuery),
    responses((status = 200, description = "Successful response", body = ManagedApiKeyList))
)]
pub(crate) async fn list_app_keys(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
    Query(query): Query<CursorQuery>,
) -> Result<Json<ManagedApiKeyList>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::AppsManage)?;
    let app = require_app(&state, tenant_id, app_id).await?;
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let records = state
        .store
        .list_app_api_keys(app.id, limit, query.cursor.map(ApiKeyId))
        .await?;
    let next_cursor = (records.len() as i64 == limit)
        .then(|| records.last().map(|record| record.id.0))
        .flatten();
    let items = records.into_iter().map(key_metadata).collect();
    Ok(Json(ManagedApiKeyList { items, next_cursor }))
}

#[utoipa::path(
    post,
    path = "/v1/apps/{app_id}/keys",
    operation_id = "createAppKey",
    tag = "apps",
    summary = "Create an app API key",
    params(("app_id" = Uuid, Path), crate::wire::IdempotencyKeyHeader),
    request_body = CreateAppKey,
    responses((status = 200, description = "Successful response", body = CreatedKey))
)]
pub(crate) async fn create_app_key(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::AppsManage)?;
    let app = require_app(&state, tenant_id, app_id).await?;
    let path = format!("/v1/apps/{app_id}/keys");
    let (key, fingerprint) = idempotency_metadata(&headers, &body, &path)?;
    if let Some(key) = key.as_deref() {
        state
            .store
            .check_tenant_idempotent_conflict(tenant_id, "tenant.app_key.create", key, &fingerprint)
            .await?;
    }
    let request: CreateAppKey = parse_body(&headers, &body)?;
    if let Some(expires_at) = request.expires_at.as_deref() {
        chrono::DateTime::parse_from_rfc3339(expires_at)
            .map_err(|_| ApiError::BadRequest("expires_at must be RFC 3339".into()))?;
    }
    let role = request.role.as_str();
    let scopes = validate_tenant_key_request(role, &request.scopes, &caller.scopes)?;
    let actor = AuditActor::from_caller(&caller);
    let Some(key) = key else {
        let mut tx = state.store.pool().begin().await.map_err(StoreError::from)?;
        let created = create_key_tx(
            &mut tx,
            tenant_id,
            &actor,
            app.id,
            role,
            &scopes,
            request.expires_at.as_deref(),
        )
        .await?;
        tx.commit().await.map_err(StoreError::from)?;
        return Ok(Json(created).into_response());
    };
    let result = state
        .store
        .idempotent_tenant(
            tenant_id,
            "tenant.app_key.create",
            &key,
            &fingerprint,
            |tx| {
                Box::pin(async move {
                    let created = create_key_tx(
                        tx,
                        tenant_id,
                        &actor,
                        app.id,
                        role,
                        &scopes,
                        request.expires_at.as_deref(),
                    )
                    .await?;
                    encode_response(&created)
                })
            },
        )
        .await?;
    crate::idempotency::json_response(result.status, result.body)
}

#[utoipa::path(
    get,
    path = "/v1/apps/{app_id}/keys/{key_id}",
    operation_id = "getAppKey",
    tag = "apps",
    summary = "Read an app API key without its secret",
    params(("app_id" = Uuid, Path), ("key_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = ManagedApiKeyInfo))
)]
pub(crate) async fn get_app_key(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path((app_id, key_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<ManagedApiKeyInfo>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::AppsManage)?;
    let app = require_app(&state, tenant_id, app_id).await?;
    let metadata = state
        .store
        .get_app_api_key(app.id, ApiKeyId(key_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("key not found".into()))?;
    Ok(Json(key_metadata(metadata)))
}

#[utoipa::path(
    post,
    path = "/v1/apps/{app_id}/keys/{key_id}/rotate",
    operation_id = "rotateAppKey",
    tag = "apps",
    summary = "Rotate an app API key with an overlap",
    params(("app_id" = Uuid, Path), ("key_id" = Uuid, Path)),
    request_body = RotateKey,
    responses((status = 200, description = "Successful response", body = CreatedKey))
)]
pub(crate) async fn rotate_app_key(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path((app_id, key_id)): Path<(Uuid, Uuid)>,
    Json(request): Json<RotateKey>,
) -> Result<Json<CreatedKey>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::AppsManage)?;
    let app = require_app(&state, tenant_id, app_id).await?;
    if !(0..=31_536_000).contains(&request.overlap_seconds) {
        return Err(ApiError::BadRequest(
            "overlap_seconds must be between 0 and 31536000".into(),
        ));
    }
    let metadata = state
        .store
        .get_app_api_key(app.id, ApiKeyId(key_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("key not found".into()))?;
    let _ = validate_tenant_key_request(&metadata.role, &metadata.scopes, &caller.scopes)?;
    let new_key_id = ApiKeyId::new();
    let secret = generate_api_key("sapk_");
    let rotated = state
        .store
        .rotate_api_key(
            ApiKeyId(key_id),
            new_key_id,
            &hash_credential(&secret),
            request.overlap_seconds,
        )
        .await?;
    if !rotated {
        return Err(ApiError::NotFound("key not found".into()));
    }
    audit_tenant_change(
        &state,
        &caller,
        tenant_id,
        "key.rotate",
        "api_key",
        &key_id.to_string(),
        json!({"id": key_id, "app_id": app.id.0}),
        json!({
            "new_key_id": new_key_id.0,
            "app_id": app.id.0,
            "overlap_seconds": request.overlap_seconds,
        }),
    )
    .await?;
    Ok(Json(CreatedKey {
        id: new_key_id.0,
        key: secret,
    }))
}

#[utoipa::path(
    delete,
    path = "/v1/apps/{app_id}/keys/{key_id}",
    operation_id = "revokeAppKey",
    tag = "apps",
    summary = "Revoke an app API key",
    params(("app_id" = Uuid, Path), ("key_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = RevokedKey))
)]
pub(crate) async fn revoke_app_key(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path((app_id, key_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<RevokedKey>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::AppsManage)?;
    let app = require_app(&state, tenant_id, app_id).await?;
    let metadata = state
        .store
        .get_app_api_key(app.id, ApiKeyId(key_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("key not found".into()))?;
    let revoked = state
        .store
        .revoke_app_api_key(app.id, ApiKeyId(key_id))
        .await?;
    if !revoked {
        return Err(ApiError::NotFound("key not found".into()));
    }
    crate::recording_credentials::close_principal(
        metadata.principal_id,
        crate::recording_credentials::CloseReason::CredentialRevoked,
    );
    audit_tenant_change(
        &state,
        &caller,
        tenant_id,
        "key.revoke",
        "api_key",
        &key_id.to_string(),
        json!({"id": key_id, "app_id": app.id.0, "revoked": false}),
        json!({"id": key_id, "app_id": app.id.0, "revoked": true}),
    )
    .await?;
    Ok(Json(RevokedKey { revoked: true }))
}

#[utoipa::path(
    get,
    path = "/v1/apps/{app_id}/oauth-clients",
    operation_id = "listAppOAuthClients",
    tag = "apps",
    summary = "List an app's OAuth clients",
    params(("app_id" = Uuid, Path), CursorQuery),
    responses((status = 200, description = "Successful response", body = OAuthClientPage))
)]
pub(crate) async fn list_app_oauth_clients(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
    Query(query): Query<CursorQuery>,
) -> Result<Json<OAuthClientPage>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::ClientsManage)?;
    let app = require_app(&state, tenant_id, app_id).await?;
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let records = state
        .store
        .list_oauth_clients_page(tenant_id, app.id, limit, query.cursor.map(OAuthClientId))
        .await?;
    let next_cursor = (records.len() as i64 == limit)
        .then(|| records.last().map(|record| record.id.0))
        .flatten();
    let items = records.into_iter().map(client_info).collect();
    Ok(Json(OAuthClientPage { items, next_cursor }))
}

#[utoipa::path(
    post,
    path = "/v1/apps/{app_id}/oauth-clients",
    operation_id = "createAppOAuthClient",
    tag = "apps",
    summary = "Register an OAuth client for an app",
    params(("app_id" = Uuid, Path), crate::wire::IdempotencyKeyHeader),
    request_body = CreateManagedOAuthClient,
    responses((status = 200, description = "Successful response", body = CreatedOAuthClient))
)]
pub(crate) async fn create_app_oauth_client(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::ClientsManage)?;
    let app = require_app(&state, tenant_id, app_id).await?;
    let path = format!("/v1/apps/{app_id}/oauth-clients");
    let (key, fingerprint) = idempotency_metadata(&headers, &body, &path)?;
    if let Some(key) = key.as_deref() {
        state
            .store
            .check_tenant_idempotent_conflict(
                tenant_id,
                "tenant.oauth_client.create",
                key,
                &fingerprint,
            )
            .await?;
    }
    let request: CreateManagedOAuthClient = parse_body(&headers, &body)?;
    let PreparedOAuthClient {
        client: new_client,
        secret,
        keys,
    } = prepare_oauth_client(
        CreateOAuthClient {
            app_id: app.id.0,
            name: request.name,
            client_type: request.client_type,
            allowed_scopes: request.allowed_scopes,
            allowed_algorithms: request.allowed_algorithms,
            jwks_url: request.jwks_url,
            jwks: request.jwks,
            workload_issuer: request.workload_issuer,
            workload_audience: request.workload_audience,
            workload_subject_patterns: request.workload_subject_patterns,
            aws_role_arn: request.aws_role_arn,
        },
        Some(&caller.scopes),
    )?;
    let actor = AuditActor::from_caller(&caller);
    let Some(key) = key else {
        let mut tx = state.store.pool().begin().await.map_err(StoreError::from)?;
        let created =
            create_client_tx(&mut tx, tenant_id, &actor, &new_client, secret, &keys).await?;
        tx.commit().await.map_err(StoreError::from)?;
        return Ok(Json(created).into_response());
    };
    let result = state
        .store
        .idempotent_tenant(
            tenant_id,
            "tenant.oauth_client.create",
            &key,
            &fingerprint,
            |tx| {
                Box::pin(async move {
                    let created =
                        create_client_tx(tx, tenant_id, &actor, &new_client, secret, &keys).await?;
                    encode_response(&created)
                })
            },
        )
        .await?;
    crate::idempotency::json_response(result.status, result.body)
}

async fn require_app_oauth_client(
    state: &AppState,
    tenant_id: TenantId,
    app_id: Uuid,
    client_id: Uuid,
) -> Result<OAuthClientRecord, ApiError> {
    let record = state
        .store
        .get_oauth_client(OAuthClientId(client_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("oauth client not found".into()))?;
    if record.tenant_id != tenant_id || record.app_id != AppId(app_id) {
        return Err(ApiError::NotFound("oauth client not found".into()));
    }
    Ok(record)
}

#[utoipa::path(
    get,
    path = "/v1/apps/{app_id}/oauth-clients/{client_id}",
    operation_id = "getAppOAuthClient",
    tag = "apps",
    summary = "Read an app OAuth client without secrets",
    params(("app_id" = Uuid, Path), ("client_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = OAuthClientInfo))
)]
pub(crate) async fn get_app_oauth_client(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path((app_id, client_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<OAuthClientInfo>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::ClientsManage)?;
    let _ = require_app(&state, tenant_id, app_id).await?;
    let record = require_app_oauth_client(&state, tenant_id, app_id, client_id).await?;
    Ok(Json(client_info(record)))
}

#[utoipa::path(
    post,
    path = "/v1/apps/{app_id}/oauth-clients/{client_id}/rotate",
    operation_id = "rotateAppOAuthClient",
    tag = "apps",
    summary = "Rotate an app OAuth client secret or signing key",
    params(("app_id" = Uuid, Path), ("client_id" = Uuid, Path)),
    request_body = RotateOAuthClient,
    responses((status = 200, description = "Successful response", body = RotatedOAuthClient))
)]
pub(crate) async fn rotate_app_oauth_client(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path((app_id, client_id)): Path<(Uuid, Uuid)>,
    Json(request): Json<RotateOAuthClient>,
) -> Result<Json<RotatedOAuthClient>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::ClientsManage)?;
    let _ = require_app(&state, tenant_id, app_id).await?;
    if !(0..=31_536_000).contains(&request.overlap_seconds) {
        return Err(ApiError::BadRequest(
            "overlap_seconds must be between 0 and 31536000".into(),
        ));
    }
    let client_id = OAuthClientId(client_id);
    let record = require_app_oauth_client(&state, tenant_id, app_id, client_id.0).await?;
    if record.revoked_at.is_some() {
        return Err(ApiError::Conflict("oauth client is revoked".into()));
    }
    if record
        .allowed_scopes
        .iter()
        .any(|scope| !caller.scopes.contains(scope))
    {
        return Err(ApiError::Forbidden);
    }
    let mut secret = None;
    let mut new_key = None;
    match record.client_type {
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
            if !record.allowed_algorithms.iter().any(|alg| alg == &jwk.alg) {
                return Err(ApiError::BadRequest(format!(
                    "signing key algorithm is not in allowed_algorithms: {}",
                    jwk.alg
                )));
            }
            let _ = crate::oauth::validate_jwk_input(&jwk.kid, &jwk.alg, &jwk.jwk)
                .map_err(ApiError::BadRequest)?;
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
    let new_key_info = new_key.as_ref().and_then(|key| {
        updated
            .keys
            .iter()
            .find(|entry| entry.id == key.id)
            .cloned()
            .map(key_info)
    });
    audit_tenant_change(
        &state,
        &caller,
        tenant_id,
        "oauth_client.rotate",
        "oauth_client",
        &client_id.to_string(),
        client_audit_summary(&record),
        json!({
            "client": client_audit_summary(&updated),
            "overlap_seconds": request.overlap_seconds,
        }),
    )
    .await?;
    Ok(Json(RotatedOAuthClient {
        client: client_info(updated),
        secret,
        key: new_key_info,
    }))
}

#[utoipa::path(
    delete,
    path = "/v1/apps/{app_id}/oauth-clients/{client_id}",
    operation_id = "revokeAppOAuthClient",
    tag = "apps",
    summary = "Revoke an app OAuth client",
    params(("app_id" = Uuid, Path), ("client_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = RevokedOAuthClient))
)]
pub(crate) async fn revoke_app_oauth_client(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path((app_id, client_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<RevokedOAuthClient>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::ClientsManage)?;
    let _ = require_app(&state, tenant_id, app_id).await?;
    let record = require_app_oauth_client(&state, tenant_id, app_id, client_id).await?;
    let revoked = state
        .store
        .revoke_oauth_client(OAuthClientId(client_id))
        .await?;
    if !revoked {
        return Err(ApiError::NotFound("oauth client not found".into()));
    }
    audit_tenant_change(
        &state,
        &caller,
        tenant_id,
        "oauth_client.revoke",
        "oauth_client",
        &client_id.to_string(),
        client_audit_summary(&record),
        json!({"id": client_id, "app_id": app_id, "revoked": true}),
    )
    .await?;
    Ok(Json(RevokedOAuthClient { revoked: true }))
}

#[utoipa::path(
    get,
    path = "/v1/apps/{app_id}/destinations",
    operation_id = "listAppDestinations",
    tag = "apps",
    summary = "List storage destinations an app may use",
    params(("app_id" = Uuid, Path), NameCursorQuery),
    responses((status = 200, description = "Successful response", body = AllowedNamePage))
)]
pub(crate) async fn list_app_destinations(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
    Query(query): Query<NameCursorQuery>,
) -> Result<Json<AllowedNamePage>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::AppsManage)?;
    let app = require_app(&state, tenant_id, app_id).await?;
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let items = state
        .store
        .list_tenant_app_destinations(app.id, limit, query.cursor)
        .await?;
    let next_cursor = (items.len() as i64 == limit)
        .then(|| items.last().cloned())
        .flatten();
    Ok(Json(AllowedNamePage { items, next_cursor }))
}

#[utoipa::path(
    get,
    path = "/v1/apps/{app_id}/speaker-sources",
    operation_id = "listAppSpeakerSources",
    tag = "apps",
    summary = "List speaker sources an app may use",
    params(("app_id" = Uuid, Path), NameCursorQuery),
    responses((status = 200, description = "Successful response", body = AllowedNamePage))
)]
pub(crate) async fn list_app_speaker_sources(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
    Query(query): Query<NameCursorQuery>,
) -> Result<Json<AllowedNamePage>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::AppsManage)?;
    let app = require_app(&state, tenant_id, app_id).await?;
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let items = state
        .store
        .list_tenant_app_speaker_sources(app.id, limit, query.cursor)
        .await?;
    let next_cursor = (items.len() as i64 == limit)
        .then(|| items.last().cloned())
        .flatten();
    Ok(Json(AllowedNamePage { items, next_cursor }))
}

fn limit_statuses(
    scope_kind: &str,
    scope_id: &str,
    policies: &HashMap<(String, String, String), i64>,
    usage: &HashMap<(String, String, String), TenantQuotaUsageRecord>,
) -> Vec<LimitStatus> {
    crate::quotas::DIMENSIONS
        .iter()
        .map(|dimension| {
            let key = (
                scope_kind.to_owned(),
                scope_id.to_owned(),
                (*dimension).to_owned(),
            );
            let limit_value = policies.get(&key).copied();
            let current = usage.get(&key);
            LimitStatus {
                scope_kind: scope_kind.to_owned(),
                scope_id: scope_id.to_owned(),
                dimension: (*dimension).to_owned(),
                limit_value,
                used: current.map_or(0, |row| row.used),
                reserved: current.map_or(0, |row| row.reserved),
                window_start: current.map(|row| row.window_start.clone()),
            }
        })
        .collect()
}

fn policy_map(policies: &[TenantQuotaPolicyRecord]) -> HashMap<(String, String, String), i64> {
    policies
        .iter()
        .map(|policy| {
            (
                (
                    policy.scope_kind.clone(),
                    policy.scope_id.clone(),
                    policy.dimension.clone(),
                ),
                policy.limit_value,
            )
        })
        .collect()
}

fn usage_map(
    usage: &[TenantQuotaUsageRecord],
) -> HashMap<(String, String, String), TenantQuotaUsageRecord> {
    usage
        .iter()
        .map(|row| {
            (
                (
                    row.scope_kind.clone(),
                    row.scope_id.clone(),
                    row.dimension.clone(),
                ),
                row.clone(),
            )
        })
        .collect()
}

#[utoipa::path(
    get,
    path = "/v1/limits",
    operation_id = "getLimits",
    tag = "limits",
    summary = "Read tenant, app, and user limits with current use",
    params(LimitsQuery),
    responses((status = 200, description = "Successful response", body = LimitsView))
)]
pub(crate) async fn get_limits(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<LimitsQuery>,
) -> Result<Json<LimitsView>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::UsageRead)?;
    if query.user_ref.is_some() && query.app_id.is_none() {
        return Err(ApiError::BadRequest("user_ref requires app_id".into()));
    }
    let policies = policy_map(
        &state
            .store
            .list_quota_policies_for_tenant(tenant_id)
            .await?,
    );
    let usage = usage_map(&state.store.list_quota_usage_for_tenant(tenant_id).await?);
    let tenant_scope = tenant_id.to_string();
    let tenant = limit_statuses("tenant", &tenant_scope, &policies, &usage);
    let mut app_view = None;
    let mut user_view = None;
    if let Some(app_id) = query.app_id {
        let app = require_app(&state, tenant_id, app_id).await?;
        let scope_id = app.id.to_string();
        app_view = Some(limit_statuses("app", &scope_id, &policies, &usage));
        if let Some(user_ref) = query.user_ref {
            if user_ref.is_empty() || user_ref.len() > 512 {
                return Err(ApiError::BadRequest("invalid user_ref".into()));
            }
            let user_scope = format!("{}:{user_ref}", app.id);
            user_view = Some(limit_statuses("user", &user_scope, &policies, &usage));
        }
    }
    Ok(Json(LimitsView {
        tenant,
        app: app_view,
        user: user_view,
    }))
}

#[utoipa::path(
    put,
    path = "/v1/apps/{app_id}/limits",
    operation_id = "updateAppLimit",
    tag = "limits",
    summary = "Lower an app or user limit within the tenant bound",
    params(("app_id" = Uuid, Path)),
    request_body = UpdateAppLimit,
    responses(
        (status = 200, description = "Successful response", body = LimitUpdated),
        (status = 409, description = "Limit conflict")
    )
)]
pub(crate) async fn update_app_limit(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
    Json(request): Json<UpdateAppLimit>,
) -> Result<Json<LimitUpdated>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::LimitsManage)?;
    let app = require_app(&state, tenant_id, app_id).await?;
    if !crate::quotas::valid_dimension(&request.dimension) || request.limit_value < -1 {
        return Err(ApiError::BadRequest("invalid quota policy".into()));
    }
    if let Some(user_ref) = request.user_ref.as_deref()
        && (user_ref.is_empty() || user_ref.len() > 512)
    {
        return Err(ApiError::BadRequest("invalid user_ref".into()));
    }
    let bound = state
        .store
        .quota_bound_for_tenant(tenant_id, &request.dimension)
        .await?
        .ok_or_else(|| {
            ApiError::BadRequest("no tenant limit is configured for this dimension".into())
        })?;
    if bound >= 0 && (request.limit_value < 0 || request.limit_value > bound) {
        return Err(ApiError::BadRequest(format!(
            "limit_value must be between 0 and the tenant bound {bound}"
        )));
    }
    let (scope_kind, scope_id) = match request.user_ref.as_deref() {
        Some(user_ref) => ("user", format!("{}:{user_ref}", app.id)),
        None => ("app", app.id.to_string()),
    };
    let previous = state
        .store
        .set_app_quota_limit(
            tenant_id,
            scope_kind,
            &scope_id,
            &request.dimension,
            request.limit_value,
            request.expected_limit_value,
        )
        .await?;
    audit_tenant_change(
        &state,
        &caller,
        tenant_id,
        "quota.set",
        "quota_policy",
        &format!("{scope_kind}:{scope_id}"),
        json!({
            "app_id": app.id.0,
            "user_ref": request.user_ref,
            "dimension": request.dimension,
            "limit_value": previous,
        }),
        json!({
            "app_id": app.id.0,
            "user_ref": request.user_ref,
            "dimension": request.dimension,
            "limit_value": request.limit_value,
        }),
    )
    .await?;
    Ok(Json(LimitUpdated {
        scope_kind: scope_kind.to_owned(),
        scope_id,
        dimension: request.dimension,
        limit_value: request.limit_value,
        previous_limit_value: previous,
    }))
}

#[utoipa::path(
    get,
    path = "/v1/management-history",
    operation_id = "listManagementHistory",
    tag = "apps",
    summary = "Read the tenant's management audit history",
    params(AuditCursorQuery),
    responses((status = 200, description = "Successful response", body = ManagementHistoryPage))
)]
pub(crate) async fn list_management_history(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<AuditCursorQuery>,
) -> Result<Json<ManagementHistoryPage>, ApiError> {
    let tenant_id = caller.require_tenant_admin(Action::UsageRead)?;
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let events = state
        .store
        .list_tenant_audit(tenant_id, limit, query.cursor)
        .await?;
    let next_cursor = (events.len() as i64 == limit)
        .then(|| events.last().map(|event| event.id))
        .flatten();
    let items = events.into_iter().map(audit_event).collect();
    Ok(Json(ManagementHistoryPage { items, next_cursor }))
}
