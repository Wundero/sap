//! Sysadmin bootstrap and audited administrative API.

use axum::Json;
use axum::extract::{Path, State};
use sap_domain::{ApiKeyId, AppId, PrincipalId, TenantId};
use sap_store::Store;
use serde_json::json;
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{Action, AuthCaller, generate_api_key, hash_credential, valid_scope};
use crate::wire::{
    AllowDestination, AllowSpeakerSource, AllowedDestination, AllowedSpeakerSource,
    BindOidcIdentity, BoundOidcIdentity, CreateApp, CreateAppKey, CreateTenant, CreatedApp,
    CreatedKey, CreatedTenant, QuotaUpdated, RevokedKey, SetQuota,
};

/// Creates a sysadmin principal and returns its one-time key.
pub async fn bootstrap_sysadmin(store: &Store) -> Result<String, sap_store::StoreError> {
    let principal = store.create_global_principal("sysadmin").await?;
    let secret = generate_api_key("sapk_");
    store
        .create_api_key(
            ApiKeyId::new(),
            principal,
            &hash_credential(&secret),
            "sysadmin",
            &[],
            None,
        )
        .await?;
    Ok(secret)
}

#[utoipa::path(
    post,
    path = "/v1/admin/tenants",
    operation_id = "createTenant",
    tag = "admin",
    summary = "Create a tenant",
    request_body = CreateTenant,
    responses((status = 200, description = "Successful response", body = CreatedTenant))
)]
pub(crate) async fn create_tenant(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Json(request): Json<CreateTenant>,
) -> Result<Json<CreatedTenant>, ApiError> {
    caller.require(Action::Admin)?;
    let id = TenantId::new();
    state.store.create_tenant(id, &request.name).await?;
    state
        .store
        .audit(
            caller.principal_id,
            "tenant.create",
            "tenant",
            &id.to_string(),
            json!({"name": request.name}),
        )
        .await?;
    Ok(Json(CreatedTenant { id: id.0 }))
}

#[utoipa::path(
    post,
    path = "/v1/admin/apps",
    operation_id = "createApp",
    tag = "admin",
    summary = "Create an app",
    request_body = CreateApp,
    responses((status = 200, description = "Successful response", body = CreatedApp))
)]
pub(crate) async fn create_app(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Json(request): Json<CreateApp>,
) -> Result<Json<CreatedApp>, ApiError> {
    caller.require(Action::Admin)?;
    let id = AppId::new();
    let tenant_id = TenantId(request.tenant_id);
    let principal_id = state.store.create_app(id, tenant_id, &request.name).await?;
    state
        .store
        .audit(
            caller.principal_id,
            "app.create",
            "app",
            &id.to_string(),
            json!({"tenant_id": tenant_id, "name": request.name,
                   "principal_id": principal_id}),
        )
        .await?;
    Ok(Json(CreatedApp {
        id: id.0,
        principal_id: principal_id.0,
    }))
}

#[utoipa::path(
    post,
    path = "/v1/admin/apps/{app_id}/keys",
    operation_id = "createAppKey",
    tag = "admin",
    summary = "Create an app API key",
    params(("app_id" = Uuid, Path)),
    request_body = CreateAppKey,
    responses((status = 200, description = "Successful response", body = CreatedKey))
)]
pub(crate) async fn create_app_key(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
    Json(request): Json<CreateAppKey>,
) -> Result<Json<CreatedKey>, ApiError> {
    caller.require(Action::Admin)?;
    let role = request.role.as_str();
    validate_key_request(role, &request.scopes)?;
    let app_id = AppId(app_id);
    let principal_id = state
        .store
        .app_principal(app_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("app not found".into()))?;
    let (key_id, secret) = issue_key(
        &state.store,
        principal_id,
        role,
        &request.scopes,
        request.expires_at.as_deref(),
    )
    .await?;
    state
        .store
        .audit(
            caller.principal_id,
            "key.create",
            "api_key",
            &key_id.to_string(),
            json!({"app_id": app_id, "role": role, "scopes": request.scopes,
                   "expires_at": request.expires_at}),
        )
        .await?;
    Ok(Json(CreatedKey {
        id: key_id.0,
        key: secret,
    }))
}

fn validate_key_request(role: &str, scopes: &[String]) -> Result<(), ApiError> {
    if !matches!(role, "member" | "viewer") {
        return Err(ApiError::BadRequest(
            "app key role must be member or viewer".into(),
        ));
    }
    if scopes.iter().any(|scope| !valid_scope(scope)) {
        return Err(ApiError::BadRequest("unknown scope".into()));
    }
    if role == "viewer" && !scopes.is_empty() {
        return Err(ApiError::BadRequest(
            "viewer keys do not take scopes".into(),
        ));
    }
    Ok(())
}

#[utoipa::path(
    delete,
    path = "/v1/admin/keys/{key_id}",
    operation_id = "revokeKey",
    tag = "admin",
    summary = "Revoke an API key",
    params(("key_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = RevokedKey))
)]
pub(crate) async fn revoke_key(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(key_id): Path<Uuid>,
) -> Result<Json<RevokedKey>, ApiError> {
    caller.require(Action::Admin)?;
    let revoked = state.store.revoke_api_key(ApiKeyId(key_id)).await?;
    if !revoked {
        return Err(ApiError::NotFound("key not found".into()));
    }
    state
        .store
        .audit(
            caller.principal_id,
            "key.revoke",
            "api_key",
            &key_id.to_string(),
            json!({}),
        )
        .await?;
    Ok(Json(RevokedKey { revoked: true }))
}

#[utoipa::path(
    post,
    path = "/v1/admin/apps/{app_id}/destinations",
    operation_id = "allowDestination",
    tag = "admin",
    summary = "Allow an audio destination",
    params(("app_id" = Uuid, Path)),
    request_body = AllowDestination,
    responses((status = 200, description = "Successful response", body = AllowedDestination))
)]
pub(crate) async fn allow_destination(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
    Json(request): Json<AllowDestination>,
) -> Result<Json<AllowedDestination>, ApiError> {
    caller.require(Action::Admin)?;
    let app_id = AppId(app_id);
    if state.store.app_principal(app_id).await?.is_none() {
        return Err(ApiError::NotFound("app not found".into()));
    }
    state.store.allow_destination(app_id, &request.name).await?;
    state
        .store
        .audit(
            caller.principal_id,
            "destination.allow",
            "app",
            &app_id.to_string(),
            json!({"name": request.name}),
        )
        .await?;
    Ok(Json(AllowedDestination { allowed: true }))
}

#[utoipa::path(
    post,
    path = "/v1/admin/apps/{app_id}/speaker-sources",
    operation_id = "allowSpeakerSource",
    tag = "admin",
    summary = "Allow a named speaker source",
    params(("app_id" = Uuid, Path)),
    request_body = AllowSpeakerSource,
    responses((status = 200, description = "Successful response", body = AllowedSpeakerSource))
)]
pub(crate) async fn allow_speaker_source(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
    Json(request): Json<AllowSpeakerSource>,
) -> Result<Json<AllowedSpeakerSource>, ApiError> {
    caller.require(Action::Admin)?;
    let app_id = AppId(app_id);
    if state.store.app_principal(app_id).await?.is_none() {
        return Err(ApiError::NotFound("app not found".into()));
    }
    if request.name.is_empty() || request.name.len() > 128 {
        return Err(ApiError::BadRequest("invalid speaker source name".into()));
    }
    state
        .store
        .allow_speaker_source(app_id, &request.name)
        .await?;
    state
        .store
        .audit(
            caller.principal_id,
            "speaker_source.allow",
            "app",
            &app_id.to_string(),
            json!({"name": request.name}),
        )
        .await?;
    Ok(Json(AllowedSpeakerSource { allowed: true }))
}

#[utoipa::path(
    post,
    path = "/v1/admin/oidc-identities",
    operation_id = "bindOidcIdentity",
    tag = "admin",
    summary = "Bind an OIDC identity",
    request_body = BindOidcIdentity,
    responses((status = 200, description = "Successful response", body = BoundOidcIdentity))
)]
pub(crate) async fn bind_oidc(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Json(request): Json<BindOidcIdentity>,
) -> Result<Json<BoundOidcIdentity>, ApiError> {
    caller.require(Action::Admin)?;
    let app_id = AppId(request.app_id);
    let role = request.role.as_str();
    validate_key_request(role, &request.scopes)?;
    let principal_id = state
        .store
        .app_principal(app_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("app not found".into()))?;
    state
        .store
        .create_oidc_identity(
            &request.issuer,
            &request.subject,
            principal_id,
            role,
            &request.scopes,
        )
        .await?;
    state
        .store
        .audit(
            caller.principal_id,
            "oidc.bind",
            "app",
            &app_id.to_string(),
            json!({"issuer": request.issuer, "subject": request.subject,
                   "role": role, "scopes": request.scopes}),
        )
        .await?;
    Ok(Json(BoundOidcIdentity {
        principal_id: principal_id.0,
    }))
}

#[utoipa::path(
    post,
    path = "/v1/admin/quotas",
    operation_id = "setQuota",
    tag = "admin",
    summary = "Set a quota policy",
    request_body = SetQuota,
    responses((status = 200, description = "Successful response", body = QuotaUpdated))
)]
pub(crate) async fn set_quota(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Json(request): Json<SetQuota>,
) -> Result<Json<QuotaUpdated>, ApiError> {
    caller.require(Action::Admin)?;
    if !crate::quotas::valid_dimension(&request.dimension) || request.limit_value < -1 {
        return Err(ApiError::BadRequest("invalid quota policy".into()));
    }
    let tenant_id = TenantId(request.tenant_id);
    let app_id = request.app_id.map(AppId);
    let (scope_kind, scope_id) = match (&request.user_ref, app_id) {
        (Some(user_ref), Some(app_id)) => {
            if user_ref.is_empty() || user_ref.len() > 512 {
                return Err(ApiError::BadRequest("invalid user_ref".into()));
            }
            ("user", format!("{app_id}:{user_ref}"))
        }
        (Some(_), None) => {
            return Err(ApiError::BadRequest("user quota requires app_id".into()));
        }
        (None, Some(app_id)) => ("app", app_id.to_string()),
        (None, None) => ("tenant", tenant_id.to_string()),
    };
    state
        .store
        .set_quota_policy(
            tenant_id,
            scope_kind,
            &scope_id,
            &request.dimension,
            request.limit_value,
        )
        .await?;
    state
        .store
        .audit(
            caller.principal_id,
            "quota.set",
            "quota_policy",
            &format!("{scope_kind}:{scope_id}"),
            json!({"tenant_id": tenant_id, "dimension": request.dimension,
                   "limit_value": request.limit_value}),
        )
        .await?;
    Ok(Json(QuotaUpdated { updated: true }))
}

#[utoipa::path(
    post,
    path = "/v1/admin/worker-keys",
    operation_id = "createWorkerKey",
    tag = "admin",
    summary = "Create a worker credential",
    responses((status = 200, description = "Successful response", body = CreatedKey))
)]
pub(crate) async fn create_worker_key(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
) -> Result<Json<CreatedKey>, ApiError> {
    caller.require(Action::Admin)?;
    let principal = state.store.create_global_principal("service").await?;
    let (key_id, secret) = issue_key(&state.store, principal, "worker", &[], None).await?;
    state
        .store
        .audit(
            caller.principal_id,
            "key.create",
            "service_key",
            &key_id.to_string(),
            json!({"role": "worker"}),
        )
        .await?;
    Ok(Json(CreatedKey {
        id: key_id.0,
        key: secret,
    }))
}

async fn issue_key(
    store: &Store,
    principal_id: PrincipalId,
    role: &str,
    scopes: &[String],
    expires_at: Option<&str>,
) -> Result<(ApiKeyId, String), sap_store::StoreError> {
    let secret = generate_api_key("sapk_");
    let key_id = ApiKeyId::new();
    store
        .create_api_key(
            key_id,
            principal_id,
            &hash_credential(&secret),
            role,
            scopes,
            expires_at,
        )
        .await?;
    Ok((key_id, secret))
}
