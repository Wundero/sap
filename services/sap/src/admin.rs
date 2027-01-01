//! Sysadmin bootstrap and audited administrative API.

use axum::Json;
use axum::extract::{Path, State};
use sap_domain::{ApiKeyId, AppId, PrincipalId, TenantId, TenantState};
use sap_store::{Store, TenantRecord};
use serde_json::json;
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{Action, AuthCaller, generate_api_key, hash_credential, valid_scope};
use crate::wire::{
    AllowDestination, AllowSpeakerSource, AllowedDestination, AllowedSpeakerSource,
    BindOidcIdentity, BoundOidcIdentity, CreateApp, CreateAppKey, CreateTenant, CreateTenantKey,
    CreatedApp, CreatedKey, CreatedTenant, QuotaUpdated, RevokedKey, RotateKey, SetQuota,
    TenantApiKeyInfo, TenantApiKeyList, TenantInfo, TenantList, UpdateTenant,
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

/// Creates the first tenant for a single-tenant deployment through the normal creation path.
pub async fn bootstrap_first_tenant(
    store: &Store,
    name: &str,
) -> Result<TenantRecord, sap_store::StoreError> {
    store
        .create_tenant_with_state(TenantId::new(), name, TenantState::Active)
        .await
}

fn tenant_info(record: TenantRecord) -> TenantInfo {
    TenantInfo {
        id: record.id.0,
        name: record.name,
        state: record.state,
        created_at: record.created_at,
        updated_at: record.updated_at,
    }
}

#[utoipa::path(
    get,
    path = "/v1/admin/tenants",
    operation_id = "listTenants",
    tag = "admin",
    summary = "List tenants",
    responses((status = 200, description = "Successful response", body = TenantList))
)]
pub(crate) async fn list_tenants(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
) -> Result<Json<TenantList>, ApiError> {
    caller.require(Action::Admin)?;
    let tenants = state
        .store
        .list_tenants()
        .await?
        .into_iter()
        .map(tenant_info)
        .collect();
    Ok(Json(TenantList { tenants }))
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
    let tenant_state = request.state.unwrap_or(TenantState::Active);
    let record = state
        .store
        .create_tenant_with_state(id, &request.name, tenant_state)
        .await?;
    state
        .store
        .audit(
            caller.principal_id,
            "tenant.create",
            "tenant",
            &id.to_string(),
            json!({"name": request.name, "state": tenant_state}),
        )
        .await?;
    Ok(Json(CreatedTenant {
        id: id.0,
        state: record.state,
    }))
}

#[utoipa::path(
    get,
    path = "/v1/admin/tenants/{tenant_id}",
    operation_id = "getTenant",
    tag = "admin",
    summary = "Get a tenant",
    params(("tenant_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = TenantInfo))
)]
pub(crate) async fn get_tenant(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(tenant_id): Path<Uuid>,
) -> Result<Json<TenantInfo>, ApiError> {
    caller.require(Action::Admin)?;
    let tenant = state
        .store
        .get_tenant(TenantId(tenant_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("tenant not found".into()))?;
    Ok(Json(tenant_info(tenant)))
}

#[utoipa::path(
    patch,
    path = "/v1/admin/tenants/{tenant_id}",
    operation_id = "updateTenant",
    tag = "admin",
    summary = "Change a tenant state",
    params(("tenant_id" = Uuid, Path)),
    request_body = UpdateTenant,
    responses((status = 200, description = "Successful response", body = TenantInfo))
)]
pub(crate) async fn update_tenant(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(tenant_id): Path<Uuid>,
    Json(request): Json<UpdateTenant>,
) -> Result<Json<TenantInfo>, ApiError> {
    caller.require(Action::Admin)?;
    let id = TenantId(tenant_id);
    let tenant = state.store.set_tenant_state(id, request.state).await?;
    state
        .store
        .audit(
            caller.principal_id,
            "tenant.state",
            "tenant",
            &id.to_string(),
            json!({"state": request.state}),
        )
        .await?;
    Ok(Json(tenant_info(tenant)))
}

#[utoipa::path(
    post,
    path = "/v1/admin/tenants/{tenant_id}/suspend",
    operation_id = "suspendTenant",
    tag = "admin",
    summary = "Suspend a tenant",
    params(("tenant_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = TenantInfo))
)]
pub(crate) async fn suspend_tenant(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(tenant_id): Path<Uuid>,
) -> Result<Json<TenantInfo>, ApiError> {
    caller.require(Action::Admin)?;
    let id = TenantId(tenant_id);
    let tenant = state
        .store
        .set_tenant_state(id, TenantState::Suspended)
        .await?;
    state
        .store
        .audit(
            caller.principal_id,
            "tenant.state",
            "tenant",
            &id.to_string(),
            json!({"state": "suspended"}),
        )
        .await?;
    Ok(Json(tenant_info(tenant)))
}

#[utoipa::path(
    post,
    path = "/v1/admin/tenants/{tenant_id}/activate",
    operation_id = "activateTenant",
    tag = "admin",
    summary = "Activate a tenant",
    params(("tenant_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = TenantInfo))
)]
pub(crate) async fn activate_tenant(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(tenant_id): Path<Uuid>,
) -> Result<Json<TenantInfo>, ApiError> {
    caller.require(Action::Admin)?;
    let id = TenantId(tenant_id);
    let tenant = state
        .store
        .set_tenant_state(id, TenantState::Active)
        .await?;
    state
        .store
        .audit(
            caller.principal_id,
            "tenant.state",
            "tenant",
            &id.to_string(),
            json!({"state": "active"}),
        )
        .await?;
    Ok(Json(tenant_info(tenant)))
}

#[utoipa::path(
    delete,
    path = "/v1/admin/tenants/{tenant_id}",
    operation_id = "deleteTenant",
    tag = "admin",
    summary = "Delete a tenant and its content",
    params(("tenant_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = TenantInfo))
)]
pub(crate) async fn delete_tenant(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(tenant_id): Path<Uuid>,
) -> Result<Json<TenantInfo>, ApiError> {
    caller.require(Action::Admin)?;
    let id = TenantId(tenant_id);
    let mut last_objects = 0;
    let mut tenant = None;
    for _ in 0..3 {
        let plan = state
            .store
            .begin_tenant_deletion(id)
            .await?
            .ok_or_else(|| ApiError::NotFound("tenant not found".into()))?;
        let keys = plan.keys();
        last_objects = keys.len();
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
                        "failed to delete tenant audio object '{key}': {error}"
                    )));
                }
            }
        }
        match state.store.finish_tenant_deletion(id, &keys).await {
            Ok(record) => {
                tenant = Some(record);
                break;
            }
            Err(sap_store::StoreError::Conflict(_)) => continue,
            Err(error) => return Err(error.into()),
        }
    }
    let tenant = tenant.ok_or_else(|| {
        ApiError::Conflict("tenant content changed during deletion; retry".into())
    })?;
    state
        .store
        .audit(
            caller.principal_id,
            "tenant.delete",
            "tenant",
            &id.to_string(),
            json!({"audio_objects": last_objects}),
        )
        .await?;
    Ok(Json(tenant_info(tenant)))
}

#[utoipa::path(
    post,
    path = "/v1/admin/tenants/{tenant_id}/keys",
    operation_id = "createTenantKey",
    tag = "admin",
    summary = "Create a tenant-level API key",
    params(("tenant_id" = Uuid, Path)),
    request_body = CreateTenantKey,
    responses((status = 200, description = "Successful response", body = CreatedKey))
)]
pub(crate) async fn create_tenant_key(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(tenant_id): Path<Uuid>,
    Json(request): Json<CreateTenantKey>,
) -> Result<Json<CreatedKey>, ApiError> {
    caller.require(Action::Admin)?;
    if request
        .role
        .as_deref()
        .is_some_and(|role| role != "tenant_admin")
    {
        return Err(ApiError::BadRequest(
            "tenant key role must be tenant_admin".into(),
        ));
    }
    if request.scopes.iter().any(|scope| !valid_scope(scope)) {
        return Err(ApiError::BadRequest("unknown scope".into()));
    }
    let tenant_id = TenantId(tenant_id);
    let key_id = ApiKeyId::new();
    let secret = generate_api_key("sapk_");
    let principal_id = state
        .store
        .create_tenant_admin_key(
            tenant_id,
            key_id,
            &hash_credential(&secret),
            &request.scopes,
            request.expires_at.as_deref(),
        )
        .await?;
    state
        .store
        .audit(
            caller.principal_id,
            "tenant.key.create",
            "api_key",
            &key_id.to_string(),
            json!({"tenant_id": tenant_id, "principal_id": principal_id,
                   "role": "tenant_admin", "scopes": request.scopes,
                   "expires_at": request.expires_at}),
        )
        .await?;
    Ok(Json(CreatedKey {
        id: key_id.0,
        key: secret,
    }))
}

#[utoipa::path(
    get,
    path = "/v1/admin/tenants/{tenant_id}/keys",
    operation_id = "listTenantKeys",
    tag = "admin",
    summary = "List tenant-level API keys",
    params(("tenant_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = TenantApiKeyList))
)]
pub(crate) async fn list_tenant_keys(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(tenant_id): Path<Uuid>,
) -> Result<Json<TenantApiKeyList>, ApiError> {
    caller.require(Action::Admin)?;
    let tenant_id = TenantId(tenant_id);
    if state.store.get_tenant(tenant_id).await?.is_none() {
        return Err(ApiError::NotFound("tenant not found".into()));
    }
    let keys = state
        .store
        .list_tenant_api_keys(tenant_id)
        .await?
        .into_iter()
        .map(|key| TenantApiKeyInfo {
            id: key.id.0,
            principal_id: key.principal_id.0,
            role: key.role,
            scopes: key.scopes,
            expires_at: key.expires_at,
            revoked_at: key.revoked_at,
            created_at: key.created_at,
            last_used_at: key.last_used_at,
        })
        .collect();
    Ok(Json(TenantApiKeyList { keys }))
}

#[utoipa::path(
    post,
    path = "/v1/admin/keys/{key_id}/rotate",
    operation_id = "rotateKey",
    tag = "admin",
    summary = "Rotate an API key with an overlap",
    params(("key_id" = Uuid, Path)),
    request_body = RotateKey,
    responses((status = 200, description = "Successful response", body = CreatedKey))
)]
pub(crate) async fn rotate_key(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(key_id): Path<Uuid>,
    Json(request): Json<RotateKey>,
) -> Result<Json<CreatedKey>, ApiError> {
    caller.require(Action::Admin)?;
    if !(0..=31_536_000).contains(&request.overlap_seconds) {
        return Err(ApiError::BadRequest(
            "overlap_seconds must be between 0 and 31536000".into(),
        ));
    }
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
    state
        .store
        .audit(
            caller.principal_id,
            "key.rotate",
            "api_key",
            &key_id.to_string(),
            json!({"new_key_id": new_key_id, "overlap_seconds": request.overlap_seconds}),
        )
        .await?;
    Ok(Json(CreatedKey {
        id: new_key_id.0,
        key: secret,
    }))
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
