//! Sysadmin bootstrap and audited administrative API.

use axum::Json;
use axum::extract::{Path, Query, State};
use sap_domain::{ApiKeyId, AppId, PrincipalId, TenantId, TenantState};
use sap_store::{
    AdminAuditFilter, AdminKeyFilter, AdminKeyRecord, AppRecord, NewAdminAudit, OidcIdentityRecord,
    QuotaPolicyFilter, QuotaPolicyRecord, Store, TenantRecord,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{
    Action, AdminAccess, AuthCaller, Caller, generate_api_key, hash_credential, valid_scope,
    validate_admin_scopes,
};
use crate::wire::{
    AdminAuditItem, AdminAuditList, AdminCredentialList, AdminModelAuditCompliance,
    AdminModelAuditItem, AdminModelAuditList, AllowDestination, AllowSpeakerSource,
    AllowedDestination, AllowedSpeakerSource, ApiKeyInfo, ApiKeyList, AppInfo, AppList,
    BindOidcIdentity, BoundOidcIdentity, CreateAdminCredential, CreateApp, CreateAppKey,
    CreateTenant, CreateTenantKey, CreatedApp, CreatedKey, CreatedTenant, DeletedResource,
    DestinationInfo, DestinationList, OidcIdentityInfo, OidcIdentityList, QuotaPolicyInfo,
    QuotaPolicyList, QuotaUpdated, RevokedKey, RotateKey, SetQuota, SpeakerSourceInfo,
    SpeakerSourceList, TenantApiKeyInfo, TenantApiKeyList, TenantInfo, TenantList,
    UpdateAdminCredential, UpdateApp, UpdateKey, UpdateOidcIdentity, UpdateQuota, UpdateTenant,
};

const DEFAULT_LIMIT: i64 = 100;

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

fn key_info(key: AdminKeyRecord) -> ApiKeyInfo {
    ApiKeyInfo {
        id: key.id.0,
        principal_id: key.principal_id.0,
        principal_kind: key.principal_kind,
        tenant_id: key.tenant_id.map(|id| id.0),
        app_id: key.app_id.map(|id| id.0),
        role: key.role,
        scopes: key.scopes,
        expires_at: key.expires_at,
        revoked_at: key.revoked_at,
        created_at: key.created_at,
        last_used_at: key.last_used_at,
    }
}

fn tenant_key_info(key: AdminKeyRecord) -> TenantApiKeyInfo {
    TenantApiKeyInfo {
        id: key.id.0,
        principal_id: key.principal_id.0,
        role: key.role,
        scopes: key.scopes,
        expires_at: key.expires_at,
        revoked_at: key.revoked_at,
        created_at: key.created_at,
        last_used_at: key.last_used_at,
    }
}

fn app_info(app: AppRecord) -> AppInfo {
    AppInfo {
        id: app.id.0,
        tenant_id: app.tenant_id.0,
        principal_id: app.principal_id.map(|id| id.0),
        created_at: app.created_at,
    }
}

fn oidc_info(identity: OidcIdentityRecord) -> OidcIdentityInfo {
    OidcIdentityInfo {
        id: identity.id,
        principal_id: identity.principal_id.0,
        tenant_id: identity.tenant_id.map(|id| id.0),
        app_id: identity.app_id.map(|id| id.0),
        issuer: identity.issuer,
        role: identity.role,
        scopes: identity.scopes,
        disabled_at: identity.disabled_at,
        created_at: identity.created_at,
    }
}

fn quota_info(policy: QuotaPolicyRecord) -> QuotaPolicyInfo {
    let app_id = match policy.scope_kind.as_str() {
        "app" => policy.scope_id.parse::<Uuid>().ok(),
        "user" => policy
            .scope_id
            .split_once(':')
            .and_then(|(app, _)| app.parse::<Uuid>().ok()),
        _ => None,
    };
    QuotaPolicyInfo {
        id: policy.id,
        tenant_id: policy.tenant_id.0,
        scope_kind: policy.scope_kind,
        app_id,
        dimension: policy.dimension,
        limit_value: policy.limit_value,
        created_at: policy.created_at,
    }
}

fn key_audit_value(key: &AdminKeyRecord) -> Value {
    json!({
        "id": key.id.0,
        "principal_id": key.principal_id.0,
        "role": key.role,
        "scopes": key.scopes,
        "tenant_id": key.tenant_id.map(|id| id.0),
        "app_id": key.app_id.map(|id| id.0),
        "expires_at": key.expires_at,
        "revoked_at": key.revoked_at,
    })
}

fn app_audit_value(app: &AppRecord) -> Value {
    json!({
        "id": app.id.0,
        "tenant_id": app.tenant_id.0,
        "principal_id": app.principal_id.map(|id| id.0),
    })
}

fn identity_audit_value(identity: &OidcIdentityRecord) -> Value {
    json!({
        "id": identity.id,
        "principal_id": identity.principal_id.0,
        "tenant_id": identity.tenant_id.map(|id| id.0),
        "app_id": identity.app_id.map(|id| id.0),
        "issuer": identity.issuer,
        "role": identity.role,
        "scopes": identity.scopes,
        "disabled": identity.disabled_at.is_some(),
    })
}

fn quota_audit_value(policy: &QuotaPolicyRecord) -> Value {
    let info = quota_info(policy.clone());
    json!({
        "id": info.id,
        "tenant_id": info.tenant_id,
        "scope_kind": info.scope_kind,
        "app_id": info.app_id,
        "dimension": info.dimension,
        "limit_value": info.limit_value,
    })
}

fn require_admin(caller: &Caller, access: AdminAccess) -> Result<(), ApiError> {
    caller.require_admin(access).map_err(Into::into)
}

fn generic_key_access(key: &AdminKeyRecord, write: bool) -> AdminAccess {
    if key.principal_kind == "sysadmin" {
        AdminAccess::Credentials
    } else if key.role == "worker" || key.principal_kind == "service" {
        if write {
            AdminAccess::SettingsWrite
        } else {
            AdminAccess::SettingsRead
        }
    } else if write {
        AdminAccess::TenantsWrite
    } else {
        AdminAccess::TenantsRead
    }
}

#[allow(clippy::too_many_arguments)]
async fn audit_change(
    state: &AppState,
    caller: &Caller,
    tenant_id: Option<TenantId>,
    action: &str,
    target_type: &str,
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
            target_type: target_type.to_owned(),
            target_id: target_id.to_owned(),
            details: json!({"before": before, "after": after}),
        })
        .await?;
    Ok(())
}

fn page_limit(limit: Option<i64>, max: i64) -> Result<usize, ApiError> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=max).contains(&limit) {
        return Err(ApiError::BadRequest(format!(
            "limit must be between 1 and {max}"
        )));
    }
    Ok(usize::try_from(limit).unwrap_or(100))
}

fn paginate<T, K: Clone>(
    mut rows: Vec<T>,
    limit: usize,
    key: impl Fn(&T) -> K,
) -> (Vec<T>, Option<K>) {
    let has_more = rows.len() > limit;
    if has_more {
        rows.truncate(limit);
    }
    let next = if has_more {
        rows.last().map(&key)
    } else {
        None
    };
    (rows, next)
}

fn validate_timestamp(value: Option<&str>, name: &str) -> Result<(), ApiError> {
    if let Some(value) = value
        && chrono::DateTime::parse_from_rfc3339(value).is_err()
    {
        return Err(ApiError::BadRequest(format!("invalid {name} timestamp")));
    }
    Ok(())
}

fn validate_expiry(value: Option<&str>) -> Result<(), ApiError> {
    validate_timestamp(value, "expires_at")
}

fn validate_app_key_request(role: &str, scopes: &[String]) -> Result<(), ApiError> {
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

fn validate_tenant_key_request(role: Option<&str>, scopes: &[String]) -> Result<(), ApiError> {
    if role.is_some_and(|role| role != "tenant_admin") {
        return Err(ApiError::BadRequest(
            "tenant key role must be tenant_admin".into(),
        ));
    }
    if scopes.iter().any(|scope| !valid_scope(scope)) {
        return Err(ApiError::BadRequest("unknown scope".into()));
    }
    Ok(())
}

fn validate_key_update(role: &str, scopes: &[String]) -> Result<(), ApiError> {
    match role {
        "member" => {
            if scopes.iter().any(|scope| !valid_scope(scope)) {
                return Err(ApiError::BadRequest("unknown scope".into()));
            }
            Ok(())
        }
        "viewer" => {
            if scopes.is_empty() {
                Ok(())
            } else {
                Err(ApiError::BadRequest(
                    "viewer keys do not take scopes".into(),
                ))
            }
        }
        "tenant_admin" => {
            if scopes.iter().any(|scope| !valid_scope(scope)) {
                return Err(ApiError::BadRequest("unknown scope".into()));
            }
            Ok(())
        }
        "worker" => {
            if scopes.is_empty() {
                Ok(())
            } else {
                Err(ApiError::BadRequest(
                    "worker keys do not take scopes".into(),
                ))
            }
        }
        "sysadmin" => {
            validate_admin_scopes(scopes).map_err(|error| ApiError::BadRequest(error.into()))
        }
        _ => Err(ApiError::BadRequest("invalid key role".into())),
    }
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ListTenantsQuery {
    #[serde(default)]
    state: Option<TenantState>,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    cursor: Option<Uuid>,
}

#[utoipa::path(
    get,
    path = "/v1/admin/tenants",
    operation_id = "listTenants",
    tag = "admin",
    summary = "List tenants",
    params(ListTenantsQuery),
    responses((status = 200, description = "Successful response", body = TenantList))
)]
pub(crate) async fn list_tenants(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<ListTenantsQuery>,
) -> Result<Json<TenantList>, ApiError> {
    require_admin(&caller, AdminAccess::TenantsRead)?;
    let limit = page_limit(query.limit, 500)?;
    let rows = state
        .store
        .list_tenants_page(query.state, query.cursor.map(TenantId), limit as i64)
        .await?;
    let (rows, next_cursor) = paginate(rows, limit, |record| record.id.0);
    Ok(Json(TenantList {
        tenants: rows.into_iter().map(tenant_info).collect(),
        next_cursor,
    }))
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
    require_admin(&caller, AdminAccess::TenantsWrite)?;
    let id = TenantId::new();
    let tenant_state = request.state.unwrap_or(TenantState::Active);
    let record = state
        .store
        .create_tenant_with_state(id, &request.name, tenant_state)
        .await?;
    audit_change(
        &state,
        &caller,
        Some(id),
        "tenant.create",
        "tenant",
        &id.to_string(),
        Value::Null,
        json!({"id": id.0, "name": record.name, "state": record.state}),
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
    require_admin(&caller, AdminAccess::TenantsRead)?;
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
    summary = "Update a tenant name or lifecycle state",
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
    require_admin(&caller, AdminAccess::TenantsWrite)?;
    if request.state.is_none() && request.name.is_none() {
        return Err(ApiError::BadRequest("state or name is required".into()));
    }
    let id = TenantId(tenant_id);
    let before = state
        .store
        .get_tenant(id)
        .await?
        .ok_or_else(|| ApiError::NotFound("tenant not found".into()))?;
    let tenant = state
        .store
        .update_tenant(id, request.name.as_deref(), request.state)
        .await?;
    if tenant.state != TenantState::Active {
        crate::recording_credentials::close_tenant(
            id,
            crate::recording_credentials::CloseReason::TenantInactive,
        );
    }
    audit_change(
        &state,
        &caller,
        Some(id),
        "tenant.update",
        "tenant",
        &id.to_string(),
        json!({"id": before.id.0, "name": before.name, "state": before.state}),
        json!({"id": tenant.id.0, "name": tenant.name, "state": tenant.state}),
    )
    .await?;
    if before.state == TenantState::Pending && tenant.state == TenantState::Active {
        crate::signup::after_tenant_activated(&state, id).await;
    }
    if before.state == TenantState::Pending && tenant.state == TenantState::Rejected {
        crate::signup::after_tenant_rejected(&state, id).await;
    }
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
    require_admin(&caller, AdminAccess::TenantsWrite)?;
    let id = TenantId(tenant_id);
    let before = state
        .store
        .get_tenant(id)
        .await?
        .ok_or_else(|| ApiError::NotFound("tenant not found".into()))?;
    let tenant = state
        .store
        .set_tenant_state(id, TenantState::Suspended)
        .await?;
    crate::recording_credentials::close_tenant(
        id,
        crate::recording_credentials::CloseReason::TenantInactive,
    );
    audit_change(
        &state,
        &caller,
        Some(id),
        "tenant.state",
        "tenant",
        &id.to_string(),
        json!({"state": before.state}),
        json!({"state": tenant.state}),
    )
    .await?;
    if let Some(runtime) = state.email.as_ref()
        && let Err(error) =
            crate::email_messages::send_tenant_suspended(&state.store, &runtime.config.messages, id)
                .await
    {
        tracing::warn!(%error, "failed to enqueue tenant suspension email");
    }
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
    require_admin(&caller, AdminAccess::TenantsWrite)?;
    let id = TenantId(tenant_id);
    let before = state
        .store
        .get_tenant(id)
        .await?
        .ok_or_else(|| ApiError::NotFound("tenant not found".into()))?;
    let tenant = state
        .store
        .set_tenant_state(id, TenantState::Active)
        .await?;
    audit_change(
        &state,
        &caller,
        Some(id),
        "tenant.state",
        "tenant",
        &id.to_string(),
        json!({"state": before.state}),
        json!({"state": tenant.state}),
    )
    .await?;
    if before.state == TenantState::Pending && tenant.state == TenantState::Active {
        crate::signup::after_tenant_activated(&state, id).await;
    }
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
    require_admin(&caller, AdminAccess::TenantsWrite)?;
    let id = TenantId(tenant_id);
    let before = state
        .store
        .get_tenant(id)
        .await?
        .ok_or_else(|| ApiError::NotFound("tenant not found".into()))?;
    if before.state != TenantState::Deleting
        && let Some(runtime) = state.email.as_ref()
        && let Err(error) =
            crate::email_messages::send_tenant_deleting(&state.store, &runtime.config.messages, id)
                .await
    {
        tracing::warn!(%error, "failed to enqueue tenant deletion email");
    }
    crate::recording_credentials::close_tenant(
        id,
        crate::recording_credentials::CloseReason::TenantInactive,
    );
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
    audit_change(
        &state,
        &caller,
        Some(id),
        "tenant.delete",
        "tenant",
        &id.to_string(),
        json!({"id": before.id.0, "name": before.name, "state": before.state}),
        json!({"id": tenant.id.0, "state": tenant.state, "audio_objects": last_objects}),
    )
    .await?;
    Ok(Json(tenant_info(tenant)))
}

#[utoipa::path(
    get,
    path = "/v1/admin/tenants/{tenant_id}/keys",
    operation_id = "listTenantKeys",
    tag = "admin",
    summary = "List tenant-level API keys",
    params(("tenant_id" = Uuid, Path), PaginationQuery),
    responses((status = 200, description = "Successful response", body = TenantApiKeyList))
)]
pub(crate) async fn list_tenant_keys(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(tenant_id): Path<Uuid>,
    Query(query): Query<PaginationQuery>,
) -> Result<Json<TenantApiKeyList>, ApiError> {
    require_admin(&caller, AdminAccess::TenantsRead)?;
    let tenant_id = TenantId(tenant_id);
    if state.store.get_tenant(tenant_id).await?.is_none() {
        return Err(ApiError::NotFound("tenant not found".into()));
    }
    let limit = page_limit(query.limit, 500)?;
    let rows = state
        .store
        .list_admin_keys(&AdminKeyFilter {
            tenant_id: Some(tenant_id),
            principal_kind: Some("tenant_admin".into()),
            cursor: query.cursor.map(ApiKeyId),
            limit: limit as i64,
            ..AdminKeyFilter::default()
        })
        .await?;
    let (rows, next_cursor) = paginate(rows, limit, |key| key.id.0);
    Ok(Json(TenantApiKeyList {
        keys: rows.into_iter().map(tenant_key_info).collect(),
        next_cursor,
    }))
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
    require_admin(&caller, AdminAccess::TenantsWrite)?;
    validate_tenant_key_request(request.role.as_deref(), &request.scopes)?;
    validate_expiry(request.expires_at.as_deref())?;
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
    let after = json!({
        "id": key_id.0,
        "principal_id": principal_id.0,
        "role": "tenant_admin",
        "scopes": request.scopes,
        "expires_at": request.expires_at,
    });
    audit_change(
        &state,
        &caller,
        Some(tenant_id),
        "tenant.key.create",
        "api_key",
        &key_id.to_string(),
        Value::Null,
        after,
    )
    .await?;
    if let Some(runtime) = state.email.as_ref()
        && let Err(error) = crate::email_messages::send_credential_created(
            &state.store,
            &runtime.config.messages,
            tenant_id,
        )
        .await
    {
        tracing::warn!(%error, "failed to enqueue credential-created email");
    }
    Ok(Json(CreatedKey {
        id: key_id.0,
        key: secret,
    }))
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct PaginationQuery {
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    cursor: Option<Uuid>,
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ListAppsQuery {
    #[serde(default)]
    tenant_id: Option<Uuid>,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    cursor: Option<Uuid>,
}

#[utoipa::path(
    get,
    path = "/v1/admin/apps",
    operation_id = "listApps",
    tag = "admin",
    summary = "List apps",
    params(ListAppsQuery),
    responses((status = 200, description = "Successful response", body = AppList))
)]
pub(crate) async fn list_apps(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<ListAppsQuery>,
) -> Result<Json<AppList>, ApiError> {
    require_admin(&caller, AdminAccess::TenantsRead)?;
    let limit = page_limit(query.limit, 500)?;
    let rows = state
        .store
        .list_apps_page(
            query.tenant_id.map(TenantId),
            query.cursor.map(AppId),
            limit as i64,
        )
        .await?;
    let (rows, next_cursor) = paginate(rows, limit, |app| app.id.0);
    Ok(Json(AppList {
        apps: rows.into_iter().map(app_info).collect(),
        next_cursor,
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
    require_admin(&caller, AdminAccess::TenantsWrite)?;
    let id = AppId::new();
    let tenant_id = TenantId(request.tenant_id);
    let principal_id = state.store.create_app(id, tenant_id, &request.name).await?;
    let after = json!({
        "id": id.0,
        "tenant_id": tenant_id.0,
        "principal_id": principal_id.0,
    });
    audit_change(
        &state,
        &caller,
        Some(tenant_id),
        "app.create",
        "app",
        &id.to_string(),
        Value::Null,
        after,
    )
    .await?;
    Ok(Json(CreatedApp {
        id: id.0,
        principal_id: principal_id.0,
    }))
}

#[utoipa::path(
    get,
    path = "/v1/admin/apps/{app_id}",
    operation_id = "getApp",
    tag = "admin",
    summary = "Get an app",
    params(("app_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = AppInfo))
)]
pub(crate) async fn get_app(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
) -> Result<Json<AppInfo>, ApiError> {
    require_admin(&caller, AdminAccess::TenantsRead)?;
    let app = state
        .store
        .get_app_record(AppId(app_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("app not found".into()))?;
    Ok(Json(app_info(app)))
}

#[utoipa::path(
    patch,
    path = "/v1/admin/apps/{app_id}",
    operation_id = "updateApp",
    tag = "admin",
    summary = "Rename an app",
    params(("app_id" = Uuid, Path)),
    request_body = UpdateApp,
    responses((status = 200, description = "Successful response", body = AppInfo))
)]
pub(crate) async fn update_app(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
    Json(request): Json<UpdateApp>,
) -> Result<Json<AppInfo>, ApiError> {
    require_admin(&caller, AdminAccess::TenantsWrite)?;
    let id = AppId(app_id);
    let before = state
        .store
        .get_app_record(id)
        .await?
        .ok_or_else(|| ApiError::NotFound("app not found".into()))?;
    if !state.store.update_app_name(id, &request.name).await? {
        return Err(ApiError::NotFound("app not found".into()));
    }
    let after = state
        .store
        .get_app_record(id)
        .await?
        .ok_or_else(|| ApiError::NotFound("app not found".into()))?;
    audit_change(
        &state,
        &caller,
        Some(before.tenant_id),
        "app.update",
        "app",
        &id.to_string(),
        app_audit_value(&before),
        app_audit_value(&after),
    )
    .await?;
    Ok(Json(app_info(after)))
}

#[utoipa::path(
    delete,
    path = "/v1/admin/apps/{app_id}",
    operation_id = "deleteApp",
    tag = "admin",
    summary = "Delete an empty app",
    params(("app_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = DeletedResource))
)]
pub(crate) async fn delete_app(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
) -> Result<Json<DeletedResource>, ApiError> {
    require_admin(&caller, AdminAccess::TenantsWrite)?;
    let id = AppId(app_id);
    let before = state
        .store
        .get_app_record(id)
        .await?
        .ok_or_else(|| ApiError::NotFound("app not found".into()))?;
    if !state.store.delete_app(id).await? {
        return Err(ApiError::NotFound("app not found".into()));
    }
    crate::recording_credentials::close_app(
        id,
        crate::recording_credentials::CloseReason::CredentialRevoked,
    );
    audit_change(
        &state,
        &caller,
        Some(before.tenant_id),
        "app.delete",
        "app",
        &id.to_string(),
        app_audit_value(&before),
        Value::Null,
    )
    .await?;
    Ok(Json(DeletedResource { deleted: true }))
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ListKeysQuery {
    #[serde(default)]
    tenant_id: Option<Uuid>,
    #[serde(default)]
    app_id: Option<Uuid>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    cursor: Option<Uuid>,
}

#[utoipa::path(
    get,
    path = "/v1/admin/keys",
    operation_id = "listKeys",
    tag = "admin",
    summary = "List API keys",
    params(ListKeysQuery),
    responses((status = 200, description = "Successful response", body = ApiKeyList))
)]
pub(crate) async fn list_keys(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<ListKeysQuery>,
) -> Result<Json<ApiKeyList>, ApiError> {
    require_admin(&caller, AdminAccess::TenantsRead)?;
    let limit = page_limit(query.limit, 500)?;
    let exclude_admin = caller.require_admin(AdminAccess::Credentials).is_err();
    let rows = state
        .store
        .list_admin_keys(&AdminKeyFilter {
            tenant_id: query.tenant_id.map(TenantId),
            app_id: query.app_id.map(AppId),
            role: query.role,
            exclude_admin,
            cursor: query.cursor.map(ApiKeyId),
            limit: limit as i64,
            ..AdminKeyFilter::default()
        })
        .await?;
    let can_read_settings = caller.require_admin(AdminAccess::SettingsRead).is_ok();
    let rows: Vec<_> = rows
        .into_iter()
        .filter(|key| can_read_settings || key.role != "worker")
        .collect();
    let (rows, next_cursor) = paginate(rows, limit, |key| key.id.0);
    Ok(Json(ApiKeyList {
        keys: rows.into_iter().map(key_info).collect(),
        next_cursor,
    }))
}

#[utoipa::path(
    get,
    path = "/v1/admin/apps/{app_id}/keys",
    operation_id = "listAppKeys",
    tag = "admin",
    summary = "List app API keys",
    params(("app_id" = Uuid, Path), PaginationQuery),
    responses((status = 200, description = "Successful response", body = ApiKeyList))
)]
pub(crate) async fn list_app_keys(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
    Query(query): Query<PaginationQuery>,
) -> Result<Json<ApiKeyList>, ApiError> {
    require_admin(&caller, AdminAccess::TenantsRead)?;
    let app_id = AppId(app_id);
    if state.store.get_app_record(app_id).await?.is_none() {
        return Err(ApiError::NotFound("app not found".into()));
    }
    let limit = page_limit(query.limit, 500)?;
    let rows = state
        .store
        .list_admin_keys(&AdminKeyFilter {
            app_id: Some(app_id),
            cursor: query.cursor.map(ApiKeyId),
            limit: limit as i64,
            ..AdminKeyFilter::default()
        })
        .await?;
    let (rows, next_cursor) = paginate(rows, limit, |key| key.id.0);
    Ok(Json(ApiKeyList {
        keys: rows.into_iter().map(key_info).collect(),
        next_cursor,
    }))
}

#[utoipa::path(
    get,
    path = "/v1/admin/keys/{key_id}",
    operation_id = "getKey",
    tag = "admin",
    summary = "Get API key metadata",
    params(("key_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = ApiKeyInfo))
)]
pub(crate) async fn get_key(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(key_id): Path<Uuid>,
) -> Result<Json<ApiKeyInfo>, ApiError> {
    let key = state
        .store
        .get_admin_key(ApiKeyId(key_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("key not found".into()))?;
    let access = generic_key_access(&key, false);
    require_admin(&caller, access)?;
    Ok(Json(key_info(key)))
}

#[utoipa::path(
    patch,
    path = "/v1/admin/keys/{key_id}",
    operation_id = "updateKey",
    tag = "admin",
    summary = "Update API key scopes or expiry",
    params(("key_id" = Uuid, Path)),
    request_body = UpdateKey,
    responses((status = 200, description = "Successful response", body = ApiKeyInfo))
)]
pub(crate) async fn update_key(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(key_id): Path<Uuid>,
    Json(request): Json<UpdateKey>,
) -> Result<Json<ApiKeyInfo>, ApiError> {
    let id = ApiKeyId(key_id);
    let before = state
        .store
        .get_admin_key(id)
        .await?
        .ok_or_else(|| ApiError::NotFound("key not found".into()))?;
    let access = generic_key_access(&before, true);
    require_admin(&caller, access)?;
    if let Some(scopes) = &request.scopes {
        validate_key_update(&before.role, scopes)?;
    }
    validate_expiry(request.expires_at.as_deref())?;
    let updated = state
        .store
        .update_api_key_fields(
            id,
            request.scopes.as_deref(),
            request.expires_at.as_deref().map(Some),
        )
        .await?;
    if !updated {
        return Err(ApiError::Conflict("key is revoked or not found".into()));
    }
    let after = state
        .store
        .get_admin_key(id)
        .await?
        .ok_or_else(|| ApiError::NotFound("key not found".into()))?;
    let target_type = if after.principal_kind == "sysadmin" {
        "admin_credential"
    } else {
        "api_key"
    };
    audit_change(
        &state,
        &caller,
        before.tenant_id,
        "key.update",
        target_type,
        &id.to_string(),
        key_audit_value(&before),
        key_audit_value(&after),
    )
    .await?;
    Ok(Json(key_info(after)))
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
    require_admin(&caller, AdminAccess::TenantsWrite)?;
    let role = request.role.as_str();
    validate_app_key_request(role, &request.scopes)?;
    validate_expiry(request.expires_at.as_deref())?;
    let app_id = AppId(app_id);
    let app = state
        .store
        .get_app_record(app_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("app not found".into()))?;
    let principal_id = app
        .principal_id
        .ok_or_else(|| ApiError::NotFound("app not found".into()))?;
    let (key_id, secret) = issue_key(
        &state.store,
        principal_id,
        role,
        &request.scopes,
        request.expires_at.as_deref(),
    )
    .await?;
    let after = json!({
        "id": key_id.0,
        "principal_id": principal_id.0,
        "app_id": app_id.0,
        "role": role,
        "scopes": request.scopes,
        "expires_at": request.expires_at,
    });
    audit_change(
        &state,
        &caller,
        Some(app.tenant_id),
        "key.create",
        "api_key",
        &key_id.to_string(),
        Value::Null,
        after,
    )
    .await?;
    if let Some(runtime) = state.email.as_ref()
        && let Err(error) = crate::email_messages::send_credential_created(
            &state.store,
            &runtime.config.messages,
            app.tenant_id,
        )
        .await
    {
        tracing::warn!(%error, "failed to enqueue credential-created email");
    }
    Ok(Json(CreatedKey {
        id: key_id.0,
        key: secret,
    }))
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
    let id = ApiKeyId(key_id);
    let before = state
        .store
        .get_admin_key(id)
        .await?
        .ok_or_else(|| ApiError::NotFound("key not found".into()))?;
    let access = generic_key_access(&before, true);
    require_admin(&caller, access)?;
    let revoked = state.store.revoke_api_key(id).await?;
    if !revoked {
        return Err(ApiError::NotFound("key not found".into()));
    }
    crate::recording_credentials::close_principal(
        before.principal_id,
        crate::recording_credentials::CloseReason::CredentialRevoked,
    );
    let target_type = if before.principal_kind == "sysadmin" {
        "admin_credential"
    } else {
        "api_key"
    };
    audit_change(
        &state,
        &caller,
        before.tenant_id,
        "key.revoke",
        target_type,
        &key_id.to_string(),
        key_audit_value(&before),
        json!({"id": key_id, "revoked": true}),
    )
    .await?;
    Ok(Json(RevokedKey { revoked: true }))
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
    let id = ApiKeyId(key_id);
    let before = state
        .store
        .get_admin_key(id)
        .await?
        .ok_or_else(|| ApiError::NotFound("key not found".into()))?;
    let access = generic_key_access(&before, true);
    require_admin(&caller, access)?;
    rotate_key_inner(&state, &caller, before, request.overlap_seconds).await
}

async fn rotate_key_inner(
    state: &AppState,
    caller: &Caller,
    before: AdminKeyRecord,
    overlap_seconds: i64,
) -> Result<Json<CreatedKey>, ApiError> {
    if !(0..=31_536_000).contains(&overlap_seconds) {
        return Err(ApiError::BadRequest(
            "overlap_seconds must be between 0 and 31536000".into(),
        ));
    }
    let new_key_id = ApiKeyId::new();
    let secret = generate_api_key("sapk_");
    let rotated = state
        .store
        .rotate_api_key(
            before.id,
            new_key_id,
            &hash_credential(&secret),
            overlap_seconds,
        )
        .await?;
    if !rotated {
        return Err(ApiError::NotFound("key not found".into()));
    }
    let target_type = if before.principal_kind == "sysadmin" {
        "admin_credential"
    } else {
        "api_key"
    };
    audit_change(
        state,
        caller,
        before.tenant_id,
        "key.rotate",
        target_type,
        &before.id.to_string(),
        key_audit_value(&before),
        json!({
            "id": before.id.0,
            "new_key_id": new_key_id.0,
            "overlap_seconds": overlap_seconds,
        }),
    )
    .await?;
    Ok(Json(CreatedKey {
        id: new_key_id.0,
        key: secret,
    }))
}

// Admin credential management is full-access only.

#[utoipa::path(
    get,
    path = "/v1/admin/credentials",
    operation_id = "listAdminCredentials",
    tag = "admin",
    summary = "List scoped admin credentials",
    params(PaginationQuery),
    responses((status = 200, description = "Successful response", body = AdminCredentialList))
)]
pub(crate) async fn list_admin_credentials(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<PaginationQuery>,
) -> Result<Json<AdminCredentialList>, ApiError> {
    require_admin(&caller, AdminAccess::Credentials)?;
    let limit = page_limit(query.limit, 500)?;
    let rows = state
        .store
        .list_admin_keys(&AdminKeyFilter {
            principal_kind: Some("sysadmin".into()),
            role: Some("sysadmin".into()),
            cursor: query.cursor.map(ApiKeyId),
            limit: limit as i64,
            ..AdminKeyFilter::default()
        })
        .await?;
    let (rows, next_cursor) = paginate(rows, limit, |key| key.id.0);
    Ok(Json(AdminCredentialList {
        credentials: rows.into_iter().map(key_info).collect(),
        next_cursor,
    }))
}

#[utoipa::path(
    post,
    path = "/v1/admin/credentials",
    operation_id = "createAdminCredential",
    tag = "admin",
    summary = "Create a scoped admin credential",
    request_body = CreateAdminCredential,
    responses((status = 200, description = "Successful response", body = CreatedKey))
)]
pub(crate) async fn create_admin_credential(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Json(request): Json<CreateAdminCredential>,
) -> Result<Json<CreatedKey>, ApiError> {
    require_admin(&caller, AdminAccess::Credentials)?;
    validate_admin_scopes(&request.scopes).map_err(|error| ApiError::BadRequest(error.into()))?;
    validate_expiry(request.expires_at.as_deref())?;
    let key_id = ApiKeyId::new();
    let secret = generate_api_key("sapk_");
    let principal_id = state
        .store
        .create_admin_credential(
            key_id,
            &hash_credential(&secret),
            &request.scopes,
            request.expires_at.as_deref(),
        )
        .await?;
    let after = json!({
        "id": key_id.0,
        "principal_id": principal_id.0,
        "role": "sysadmin",
        "scopes": request.scopes,
        "expires_at": request.expires_at,
    });
    audit_change(
        &state,
        &caller,
        None,
        "admin_credential.create",
        "admin_credential",
        &key_id.to_string(),
        Value::Null,
        after,
    )
    .await?;
    Ok(Json(CreatedKey {
        id: key_id.0,
        key: secret,
    }))
}

async fn admin_credential_record(
    state: &AppState,
    key_id: ApiKeyId,
) -> Result<AdminKeyRecord, ApiError> {
    let key = state
        .store
        .get_admin_key(key_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("admin credential not found".into()))?;
    if key.principal_kind != "sysadmin" || key.role != "sysadmin" {
        return Err(ApiError::NotFound("admin credential not found".into()));
    }
    Ok(key)
}

#[utoipa::path(
    get,
    path = "/v1/admin/credentials/{key_id}",
    operation_id = "getAdminCredential",
    tag = "admin",
    summary = "Get a scoped admin credential",
    params(("key_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = ApiKeyInfo))
)]
pub(crate) async fn get_admin_credential(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(key_id): Path<Uuid>,
) -> Result<Json<ApiKeyInfo>, ApiError> {
    require_admin(&caller, AdminAccess::Credentials)?;
    let key = admin_credential_record(&state, ApiKeyId(key_id)).await?;
    Ok(Json(key_info(key)))
}

#[utoipa::path(
    patch,
    path = "/v1/admin/credentials/{key_id}",
    operation_id = "updateAdminCredential",
    tag = "admin",
    summary = "Update a scoped admin credential",
    params(("key_id" = Uuid, Path)),
    request_body = UpdateAdminCredential,
    responses((status = 200, description = "Successful response", body = ApiKeyInfo))
)]
pub(crate) async fn update_admin_credential(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(key_id): Path<Uuid>,
    Json(request): Json<UpdateAdminCredential>,
) -> Result<Json<ApiKeyInfo>, ApiError> {
    require_admin(&caller, AdminAccess::Credentials)?;
    let id = ApiKeyId(key_id);
    let before = admin_credential_record(&state, id).await?;
    if let Some(scopes) = &request.scopes {
        validate_admin_scopes(scopes).map_err(|error| ApiError::BadRequest(error.into()))?;
    }
    validate_expiry(request.expires_at.as_deref())?;
    if request.scopes.is_none() && request.expires_at.is_none() {
        return Err(ApiError::BadRequest(
            "scopes or expires_at is required".into(),
        ));
    }
    let updated = state
        .store
        .update_api_key_fields(
            id,
            request.scopes.as_deref(),
            request.expires_at.as_deref().map(Some),
        )
        .await?;
    if !updated {
        return Err(ApiError::Conflict(
            "credential is revoked or not found".into(),
        ));
    }
    let after = admin_credential_record(&state, id).await?;
    audit_change(
        &state,
        &caller,
        None,
        "admin_credential.update",
        "admin_credential",
        &id.to_string(),
        key_audit_value(&before),
        key_audit_value(&after),
    )
    .await?;
    Ok(Json(key_info(after)))
}

#[utoipa::path(
    delete,
    path = "/v1/admin/credentials/{key_id}",
    operation_id = "revokeAdminCredential",
    tag = "admin",
    summary = "Revoke a scoped admin credential",
    params(("key_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = RevokedKey))
)]
pub(crate) async fn revoke_admin_credential(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(key_id): Path<Uuid>,
) -> Result<Json<RevokedKey>, ApiError> {
    require_admin(&caller, AdminAccess::Credentials)?;
    let id = ApiKeyId(key_id);
    let before = admin_credential_record(&state, id).await?;
    let revoked = state.store.revoke_api_key(id).await?;
    if !revoked {
        return Err(ApiError::NotFound("admin credential not found".into()));
    }
    audit_change(
        &state,
        &caller,
        None,
        "admin_credential.revoke",
        "admin_credential",
        &key_id.to_string(),
        key_audit_value(&before),
        json!({"id": key_id, "revoked": true}),
    )
    .await?;
    Ok(Json(RevokedKey { revoked: true }))
}

#[utoipa::path(
    post,
    path = "/v1/admin/credentials/{key_id}/rotate",
    operation_id = "rotateAdminCredential",
    tag = "admin",
    summary = "Rotate a scoped admin credential with an overlap",
    params(("key_id" = Uuid, Path)),
    request_body = RotateKey,
    responses((status = 200, description = "Successful response", body = CreatedKey))
)]
pub(crate) async fn rotate_admin_credential(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(key_id): Path<Uuid>,
    Json(request): Json<RotateKey>,
) -> Result<Json<CreatedKey>, ApiError> {
    require_admin(&caller, AdminAccess::Credentials)?;
    let before = admin_credential_record(&state, ApiKeyId(key_id)).await?;
    rotate_key_inner(&state, &caller, before, request.overlap_seconds).await
}

// Destinations and speaker sources.

async fn app_tenant(state: &AppState, app_id: AppId) -> Result<AppRecord, ApiError> {
    state
        .store
        .get_app_record(app_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("app not found".into()))
}

fn validate_named_resource(name: &str) -> Result<(), ApiError> {
    if name.is_empty() || name.chars().count() > 128 {
        return Err(ApiError::BadRequest("invalid name".into()));
    }
    Ok(())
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
    require_admin(&caller, AdminAccess::SettingsWrite)?;
    validate_named_resource(&request.name)?;
    allow_destination_inner(&state, &caller, AppId(app_id), &request.name).await
}

async fn allow_destination_inner(
    state: &AppState,
    caller: &Caller,
    app_id: AppId,
    name: &str,
) -> Result<Json<AllowedDestination>, ApiError> {
    let app = app_tenant(state, app_id).await?;
    let before = state.store.destination_allowed(app_id, name).await?;
    state.store.allow_destination(app_id, name).await?;
    audit_change(
        state,
        caller,
        Some(app.tenant_id),
        "destination.allow",
        "app",
        &app_id.to_string(),
        json!({"app_id": app_id.0, "destination": name, "allowed": before}),
        json!({"app_id": app_id.0, "destination": name, "allowed": true}),
    )
    .await?;
    Ok(Json(AllowedDestination { allowed: true }))
}

#[utoipa::path(
    get,
    path = "/v1/admin/apps/{app_id}/destinations",
    operation_id = "listDestinations",
    tag = "admin",
    summary = "List allowed audio destinations",
    params(("app_id" = Uuid, Path), ListNamesQuery),
    responses((status = 200, description = "Successful response", body = DestinationList))
)]
pub(crate) async fn list_destinations(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
    Query(query): Query<ListNamesQuery>,
) -> Result<Json<DestinationList>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    let app_id = AppId(app_id);
    app_tenant(&state, app_id).await?;
    let limit = page_limit(query.limit, 500)?;
    let rows = state
        .store
        .list_app_destinations(app_id, query.cursor, limit as i64)
        .await?;
    let (rows, next_cursor) = paginate(rows, limit, |name| name.clone());
    Ok(Json(DestinationList {
        destinations: rows
            .into_iter()
            .map(|name| DestinationInfo { name })
            .collect(),
        next_cursor,
    }))
}

#[utoipa::path(
    get,
    path = "/v1/admin/apps/{app_id}/destinations/{name}",
    operation_id = "getDestination",
    tag = "admin",
    summary = "Get an allowed audio destination",
    params(("app_id" = Uuid, Path), ("name" = String, Path)),
    responses((status = 200, description = "Successful response", body = DestinationInfo))
)]
pub(crate) async fn get_destination(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path((app_id, name)): Path<(Uuid, String)>,
) -> Result<Json<DestinationInfo>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    let app_id = AppId(app_id);
    app_tenant(&state, app_id).await?;
    if !state.store.destination_allowed(app_id, &name).await? {
        return Err(ApiError::NotFound("destination not allowed".into()));
    }
    Ok(Json(DestinationInfo { name }))
}

#[utoipa::path(
    put,
    path = "/v1/admin/apps/{app_id}/destinations/{name}",
    operation_id = "putDestination",
    tag = "admin",
    summary = "Allow an audio destination idempotently",
    params(("app_id" = Uuid, Path), ("name" = String, Path)),
    responses((status = 200, description = "Successful response", body = AllowedDestination))
)]
pub(crate) async fn put_destination(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path((app_id, name)): Path<(Uuid, String)>,
) -> Result<Json<AllowedDestination>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsWrite)?;
    validate_named_resource(&name)?;
    allow_destination_inner(&state, &caller, AppId(app_id), &name).await
}

#[utoipa::path(
    delete,
    path = "/v1/admin/apps/{app_id}/destinations/{name}",
    operation_id = "deleteDestination",
    tag = "admin",
    summary = "Remove an allowed audio destination",
    params(("app_id" = Uuid, Path), ("name" = String, Path)),
    responses((status = 200, description = "Successful response", body = DeletedResource))
)]
pub(crate) async fn delete_destination(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path((app_id, name)): Path<(Uuid, String)>,
) -> Result<Json<DeletedResource>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsWrite)?;
    let app_id = AppId(app_id);
    let app = app_tenant(&state, app_id).await?;
    if !state.store.remove_app_destination(app_id, &name).await? {
        return Err(ApiError::NotFound("destination not allowed".into()));
    }
    audit_change(
        &state,
        &caller,
        Some(app.tenant_id),
        "destination.remove",
        "app",
        &app_id.to_string(),
        json!({"app_id": app_id.0, "destination": name, "allowed": true}),
        json!({"app_id": app_id.0, "destination": name, "allowed": false}),
    )
    .await?;
    Ok(Json(DeletedResource { deleted: true }))
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ListNamesQuery {
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    cursor: Option<String>,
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
    require_admin(&caller, AdminAccess::SettingsWrite)?;
    validate_named_resource(&request.name)?;
    allow_speaker_source_inner(&state, &caller, AppId(app_id), &request.name).await
}

async fn allow_speaker_source_inner(
    state: &AppState,
    caller: &Caller,
    app_id: AppId,
    name: &str,
) -> Result<Json<AllowedSpeakerSource>, ApiError> {
    let app = app_tenant(state, app_id).await?;
    let before = state.store.speaker_source_allowed(app_id, name).await?;
    state.store.allow_speaker_source(app_id, name).await?;
    audit_change(
        state,
        caller,
        Some(app.tenant_id),
        "speaker_source.allow",
        "app",
        &app_id.to_string(),
        json!({"app_id": app_id.0, "source": name, "allowed": before}),
        json!({"app_id": app_id.0, "source": name, "allowed": true}),
    )
    .await?;
    Ok(Json(AllowedSpeakerSource { allowed: true }))
}

#[utoipa::path(
    get,
    path = "/v1/admin/apps/{app_id}/speaker-sources",
    operation_id = "listSpeakerSources",
    tag = "admin",
    summary = "List allowed speaker sources",
    params(("app_id" = Uuid, Path), ListNamesQuery),
    responses((status = 200, description = "Successful response", body = SpeakerSourceList))
)]
pub(crate) async fn list_speaker_sources(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
    Query(query): Query<ListNamesQuery>,
) -> Result<Json<SpeakerSourceList>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    let app_id = AppId(app_id);
    app_tenant(&state, app_id).await?;
    let limit = page_limit(query.limit, 500)?;
    let rows = state
        .store
        .list_app_speaker_sources(app_id, query.cursor, limit as i64)
        .await?;
    let (rows, next_cursor) = paginate(rows, limit, |name| name.clone());
    Ok(Json(SpeakerSourceList {
        sources: rows
            .into_iter()
            .map(|name| SpeakerSourceInfo { name })
            .collect(),
        next_cursor,
    }))
}

#[utoipa::path(
    get,
    path = "/v1/admin/apps/{app_id}/speaker-sources/{name}",
    operation_id = "getSpeakerSource",
    tag = "admin",
    summary = "Get an allowed speaker source",
    params(("app_id" = Uuid, Path), ("name" = String, Path)),
    responses((status = 200, description = "Successful response", body = SpeakerSourceInfo))
)]
pub(crate) async fn get_speaker_source(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path((app_id, name)): Path<(Uuid, String)>,
) -> Result<Json<SpeakerSourceInfo>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    let app_id = AppId(app_id);
    app_tenant(&state, app_id).await?;
    if !state.store.speaker_source_allowed(app_id, &name).await? {
        return Err(ApiError::NotFound("speaker source not allowed".into()));
    }
    Ok(Json(SpeakerSourceInfo { name }))
}

#[utoipa::path(
    put,
    path = "/v1/admin/apps/{app_id}/speaker-sources/{name}",
    operation_id = "putSpeakerSource",
    tag = "admin",
    summary = "Allow a speaker source idempotently",
    params(("app_id" = Uuid, Path), ("name" = String, Path)),
    responses((status = 200, description = "Successful response", body = AllowedSpeakerSource))
)]
pub(crate) async fn put_speaker_source(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path((app_id, name)): Path<(Uuid, String)>,
) -> Result<Json<AllowedSpeakerSource>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsWrite)?;
    validate_named_resource(&name)?;
    allow_speaker_source_inner(&state, &caller, AppId(app_id), &name).await
}

#[utoipa::path(
    delete,
    path = "/v1/admin/apps/{app_id}/speaker-sources/{name}",
    operation_id = "deleteSpeakerSource",
    tag = "admin",
    summary = "Remove an allowed speaker source",
    params(("app_id" = Uuid, Path), ("name" = String, Path)),
    responses((status = 200, description = "Successful response", body = DeletedResource))
)]
pub(crate) async fn delete_speaker_source(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path((app_id, name)): Path<(Uuid, String)>,
) -> Result<Json<DeletedResource>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsWrite)?;
    let app_id = AppId(app_id);
    let app = app_tenant(&state, app_id).await?;
    if !state.store.remove_app_speaker_source(app_id, &name).await? {
        return Err(ApiError::NotFound("speaker source not allowed".into()));
    }
    audit_change(
        &state,
        &caller,
        Some(app.tenant_id),
        "speaker_source.remove",
        "app",
        &app_id.to_string(),
        json!({"app_id": app_id.0, "source": name, "allowed": true}),
        json!({"app_id": app_id.0, "source": name, "allowed": false}),
    )
    .await?;
    Ok(Json(DeletedResource { deleted: true }))
}

// Identity mappings.

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ListOidcQuery {
    #[serde(default)]
    app_id: Option<Uuid>,
    #[serde(default)]
    principal_id: Option<Uuid>,
    #[serde(default)]
    issuer: Option<String>,
    #[serde(default)]
    include_disabled: Option<bool>,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    cursor: Option<Uuid>,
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
    require_admin(&caller, AdminAccess::SettingsWrite)?;
    let app_id = AppId(request.app_id);
    let role = request.role.as_str();
    validate_app_key_request(role, &request.scopes)?;
    let app = app_tenant(&state, app_id).await?;
    let principal_id = app
        .principal_id
        .ok_or_else(|| ApiError::NotFound("app not found".into()))?;
    let id = state
        .store
        .create_oidc_identity_record(
            &request.issuer,
            &request.subject,
            principal_id,
            role,
            &request.scopes,
        )
        .await?;
    let after = json!({
        "id": id,
        "principal_id": principal_id.0,
        "app_id": app_id.0,
        "issuer": request.issuer,
        "role": role,
        "scopes": request.scopes,
    });
    audit_change(
        &state,
        &caller,
        Some(app.tenant_id),
        "oidc.bind",
        "app",
        &app_id.to_string(),
        Value::Null,
        after,
    )
    .await?;
    Ok(Json(BoundOidcIdentity {
        id,
        principal_id: principal_id.0,
    }))
}

#[utoipa::path(
    get,
    path = "/v1/admin/oidc-identities",
    operation_id = "listOidcIdentities",
    tag = "admin",
    summary = "List OIDC identity mappings",
    params(ListOidcQuery),
    responses((status = 200, description = "Successful response", body = OidcIdentityList))
)]
pub(crate) async fn list_oidc_identities(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<ListOidcQuery>,
) -> Result<Json<OidcIdentityList>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    let limit = page_limit(query.limit, 500)?;
    let rows = state
        .store
        .list_oidc_identities(
            query.app_id.map(AppId),
            query.principal_id.map(PrincipalId),
            query.issuer,
            query.include_disabled.unwrap_or(false),
            query.cursor,
            limit as i64,
        )
        .await?;
    let (rows, next_cursor) = paginate(rows, limit, |identity| identity.id);
    Ok(Json(OidcIdentityList {
        identities: rows.into_iter().map(oidc_info).collect(),
        next_cursor,
    }))
}

#[utoipa::path(
    get,
    path = "/v1/admin/oidc-identities/{identity_id}",
    operation_id = "getOidcIdentity",
    tag = "admin",
    summary = "Get an OIDC identity mapping",
    params(("identity_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = OidcIdentityInfo))
)]
pub(crate) async fn get_oidc_identity(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(identity_id): Path<Uuid>,
) -> Result<Json<OidcIdentityInfo>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    let identity = state
        .store
        .get_oidc_identity(identity_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("identity mapping not found".into()))?;
    Ok(Json(oidc_info(identity)))
}

#[utoipa::path(
    patch,
    path = "/v1/admin/oidc-identities/{identity_id}",
    operation_id = "updateOidcIdentity",
    tag = "admin",
    summary = "Update an OIDC identity mapping",
    params(("identity_id" = Uuid, Path)),
    request_body = UpdateOidcIdentity,
    responses((status = 200, description = "Successful response", body = OidcIdentityInfo))
)]
pub(crate) async fn update_oidc_identity(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(identity_id): Path<Uuid>,
    Json(request): Json<UpdateOidcIdentity>,
) -> Result<Json<OidcIdentityInfo>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsWrite)?;
    let before = state
        .store
        .get_oidc_identity(identity_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("identity mapping not found".into()))?;
    if let Some(role) = request.role.as_ref() {
        validate_app_key_request(
            role.as_str(),
            request.scopes.as_deref().unwrap_or(&before.scopes),
        )?;
    }
    if let Some(scopes) = &request.scopes
        && request.role.is_none()
    {
        validate_app_key_request(&before.role, scopes)?;
    }
    let updated = state
        .store
        .update_oidc_identity(
            identity_id,
            request.role.as_ref().map(|role| role.as_str()),
            request.scopes.as_deref(),
            request.disabled,
        )
        .await?;
    if !updated {
        return Err(ApiError::NotFound("identity mapping not found".into()));
    }
    let after = state
        .store
        .get_oidc_identity(identity_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("identity mapping not found".into()))?;
    audit_change(
        &state,
        &caller,
        before.tenant_id,
        "oidc.update",
        "app",
        &before
            .app_id
            .map_or_else(|| identity_id.to_string(), |id| id.to_string()),
        identity_audit_value(&before),
        identity_audit_value(&after),
    )
    .await?;
    Ok(Json(oidc_info(after)))
}

#[utoipa::path(
    delete,
    path = "/v1/admin/oidc-identities/{identity_id}",
    operation_id = "deleteOidcIdentity",
    tag = "admin",
    summary = "Delete an OIDC identity mapping",
    params(("identity_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = DeletedResource))
)]
pub(crate) async fn delete_oidc_identity(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(identity_id): Path<Uuid>,
) -> Result<Json<DeletedResource>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsWrite)?;
    let before = state
        .store
        .get_oidc_identity(identity_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("identity mapping not found".into()))?;
    if !state.store.delete_oidc_identity(identity_id).await? {
        return Err(ApiError::NotFound("identity mapping not found".into()));
    }
    audit_change(
        &state,
        &caller,
        before.tenant_id,
        "oidc.delete",
        "app",
        &before
            .app_id
            .map_or_else(|| identity_id.to_string(), |id| id.to_string()),
        identity_audit_value(&before),
        Value::Null,
    )
    .await?;
    Ok(Json(DeletedResource { deleted: true }))
}

// Quotas.

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ListQuotasQuery {
    #[serde(default)]
    tenant_id: Option<Uuid>,
    #[serde(default)]
    app_id: Option<Uuid>,
    #[serde(default)]
    scope_kind: Option<String>,
    #[serde(default)]
    dimension: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    cursor: Option<Uuid>,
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
    require_admin(&caller, AdminAccess::TenantsWrite)?;
    if !crate::quotas::valid_dimension(&request.dimension) || request.limit_value < -1 {
        return Err(ApiError::BadRequest("invalid quota policy".into()));
    }
    let tenant_id = TenantId(request.tenant_id);
    let app_id = request.app_id.map(AppId);
    if state.store.get_tenant(tenant_id).await?.is_none() {
        return Err(ApiError::NotFound("tenant not found".into()));
    }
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
    let before = state
        .store
        .quota_policy_by_scope(tenant_id, scope_kind, &scope_id, &request.dimension)
        .await?;
    let id = state
        .store
        .upsert_quota_policy(
            tenant_id,
            scope_kind,
            &scope_id,
            &request.dimension,
            request.limit_value,
        )
        .await?;
    let after = state
        .store
        .get_quota_policy(id)
        .await?
        .ok_or_else(|| ApiError::Internal("quota policy disappeared".into()))?;
    audit_change(
        &state,
        &caller,
        Some(tenant_id),
        "quota.set",
        "quota_policy",
        &id.to_string(),
        before.as_ref().map_or(Value::Null, quota_audit_value),
        quota_audit_value(&after),
    )
    .await?;
    Ok(Json(QuotaUpdated { updated: true, id }))
}

#[utoipa::path(
    get,
    path = "/v1/admin/quotas",
    operation_id = "listQuotas",
    tag = "admin",
    summary = "List quota policies",
    params(ListQuotasQuery),
    responses((status = 200, description = "Successful response", body = QuotaPolicyList))
)]
pub(crate) async fn list_quotas(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<ListQuotasQuery>,
) -> Result<Json<QuotaPolicyList>, ApiError> {
    require_admin(&caller, AdminAccess::TenantsRead)?;
    let limit = page_limit(query.limit, 500)?;
    let rows = state
        .store
        .list_quota_policies(&QuotaPolicyFilter {
            tenant_id: query.tenant_id.map(TenantId),
            app_id: query.app_id.map(AppId),
            scope_kind: query.scope_kind,
            dimension: query.dimension,
            cursor: query.cursor,
            limit: limit as i64,
        })
        .await?;
    let (rows, next_cursor) = paginate(rows, limit, |policy| policy.id);
    Ok(Json(QuotaPolicyList {
        policies: rows.into_iter().map(quota_info).collect(),
        next_cursor,
    }))
}

#[utoipa::path(
    get,
    path = "/v1/admin/quotas/{policy_id}",
    operation_id = "getQuota",
    tag = "admin",
    summary = "Get a quota policy",
    params(("policy_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = QuotaPolicyInfo))
)]
pub(crate) async fn get_quota(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(policy_id): Path<Uuid>,
) -> Result<Json<QuotaPolicyInfo>, ApiError> {
    require_admin(&caller, AdminAccess::TenantsRead)?;
    let policy = state
        .store
        .get_quota_policy(policy_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("quota policy not found".into()))?;
    Ok(Json(quota_info(policy)))
}

#[utoipa::path(
    patch,
    path = "/v1/admin/quotas/{policy_id}",
    operation_id = "updateQuota",
    tag = "admin",
    summary = "Update a quota policy limit",
    params(("policy_id" = Uuid, Path)),
    request_body = UpdateQuota,
    responses((status = 200, description = "Successful response", body = QuotaPolicyInfo))
)]
pub(crate) async fn update_quota(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(policy_id): Path<Uuid>,
    Json(request): Json<UpdateQuota>,
) -> Result<Json<QuotaPolicyInfo>, ApiError> {
    require_admin(&caller, AdminAccess::TenantsWrite)?;
    let before = state
        .store
        .get_quota_policy(policy_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("quota policy not found".into()))?;
    if !state
        .store
        .update_quota_policy_limit(policy_id, request.limit_value)
        .await?
    {
        return Err(ApiError::NotFound("quota policy not found".into()));
    }
    let after = state
        .store
        .get_quota_policy(policy_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("quota policy not found".into()))?;
    audit_change(
        &state,
        &caller,
        Some(before.tenant_id),
        "quota.update",
        "quota_policy",
        &policy_id.to_string(),
        quota_audit_value(&before),
        quota_audit_value(&after),
    )
    .await?;
    Ok(Json(quota_info(after)))
}

#[utoipa::path(
    delete,
    path = "/v1/admin/quotas/{policy_id}",
    operation_id = "deleteQuota",
    tag = "admin",
    summary = "Delete a quota policy",
    params(("policy_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = DeletedResource))
)]
pub(crate) async fn delete_quota(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(policy_id): Path<Uuid>,
) -> Result<Json<DeletedResource>, ApiError> {
    require_admin(&caller, AdminAccess::TenantsWrite)?;
    let before = state
        .store
        .get_quota_policy(policy_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("quota policy not found".into()))?;
    if !state.store.delete_quota_policy(policy_id).await? {
        return Err(ApiError::NotFound("quota policy not found".into()));
    }
    audit_change(
        &state,
        &caller,
        Some(before.tenant_id),
        "quota.delete",
        "quota_policy",
        &policy_id.to_string(),
        quota_audit_value(&before),
        Value::Null,
    )
    .await?;
    Ok(Json(DeletedResource { deleted: true }))
}

// Worker keys.

fn as_worker_key(key: AdminKeyRecord) -> Result<AdminKeyRecord, ApiError> {
    if key.role != "worker" || key.principal_kind != "service" {
        return Err(ApiError::NotFound("worker key not found".into()));
    }
    Ok(key)
}

#[utoipa::path(
    get,
    path = "/v1/admin/worker-keys",
    operation_id = "listWorkerKeys",
    tag = "admin",
    summary = "List worker credentials",
    params(PaginationQuery),
    responses((status = 200, description = "Successful response", body = ApiKeyList))
)]
pub(crate) async fn list_worker_keys(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<PaginationQuery>,
) -> Result<Json<ApiKeyList>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    let limit = page_limit(query.limit, 500)?;
    let rows = state
        .store
        .list_admin_keys(&AdminKeyFilter {
            principal_kind: Some("service".into()),
            role: Some("worker".into()),
            cursor: query.cursor.map(ApiKeyId),
            limit: limit as i64,
            ..AdminKeyFilter::default()
        })
        .await?;
    let (rows, next_cursor) = paginate(rows, limit, |key| key.id.0);
    Ok(Json(ApiKeyList {
        keys: rows.into_iter().map(key_info).collect(),
        next_cursor,
    }))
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
    require_admin(&caller, AdminAccess::SettingsWrite)?;
    let principal = state.store.create_global_principal("service").await?;
    let (key_id, secret) = issue_key(&state.store, principal, "worker", &[], None).await?;
    audit_change(
        &state,
        &caller,
        None,
        "key.create",
        "service_key",
        &key_id.to_string(),
        Value::Null,
        json!({"id": key_id.0, "principal_id": principal.0, "role": "worker"}),
    )
    .await?;
    Ok(Json(CreatedKey {
        id: key_id.0,
        key: secret,
    }))
}

#[utoipa::path(
    get,
    path = "/v1/admin/worker-keys/{key_id}",
    operation_id = "getWorkerKey",
    tag = "admin",
    summary = "Get a worker credential",
    params(("key_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = ApiKeyInfo))
)]
pub(crate) async fn get_worker_key(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(key_id): Path<Uuid>,
) -> Result<Json<ApiKeyInfo>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsRead)?;
    let key = state
        .store
        .get_admin_key(ApiKeyId(key_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("worker key not found".into()))?;
    Ok(Json(key_info(as_worker_key(key)?)))
}

#[utoipa::path(
    patch,
    path = "/v1/admin/worker-keys/{key_id}",
    operation_id = "updateWorkerKey",
    tag = "admin",
    summary = "Update a worker credential expiry",
    params(("key_id" = Uuid, Path)),
    request_body = UpdateKey,
    responses((status = 200, description = "Successful response", body = ApiKeyInfo))
)]
pub(crate) async fn update_worker_key(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(key_id): Path<Uuid>,
    Json(request): Json<UpdateKey>,
) -> Result<Json<ApiKeyInfo>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsWrite)?;
    let id = ApiKeyId(key_id);
    let before = as_worker_key(
        state
            .store
            .get_admin_key(id)
            .await?
            .ok_or_else(|| ApiError::NotFound("worker key not found".into()))?,
    )?;
    if request.scopes.is_some() {
        return Err(ApiError::BadRequest(
            "worker keys do not take scopes".into(),
        ));
    }
    validate_expiry(request.expires_at.as_deref())?;
    if request.expires_at.is_none() {
        return Err(ApiError::BadRequest("expires_at is required".into()));
    }
    if !state
        .store
        .update_api_key_fields(id, None, request.expires_at.as_deref().map(Some))
        .await?
    {
        return Err(ApiError::Conflict(
            "worker key is revoked or not found".into(),
        ));
    }
    let after = as_worker_key(
        state
            .store
            .get_admin_key(id)
            .await?
            .ok_or_else(|| ApiError::NotFound("worker key not found".into()))?,
    )?;
    audit_change(
        &state,
        &caller,
        None,
        "key.update",
        "service_key",
        &id.to_string(),
        key_audit_value(&before),
        key_audit_value(&after),
    )
    .await?;
    Ok(Json(key_info(after)))
}

#[utoipa::path(
    delete,
    path = "/v1/admin/worker-keys/{key_id}",
    operation_id = "revokeWorkerKey",
    tag = "admin",
    summary = "Revoke a worker credential",
    params(("key_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = RevokedKey))
)]
pub(crate) async fn revoke_worker_key(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(key_id): Path<Uuid>,
) -> Result<Json<RevokedKey>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsWrite)?;
    let id = ApiKeyId(key_id);
    let before = as_worker_key(
        state
            .store
            .get_admin_key(id)
            .await?
            .ok_or_else(|| ApiError::NotFound("worker key not found".into()))?,
    )?;
    if !state.store.revoke_api_key(id).await? {
        return Err(ApiError::NotFound("worker key not found".into()));
    }
    audit_change(
        &state,
        &caller,
        None,
        "key.revoke",
        "service_key",
        &key_id.to_string(),
        key_audit_value(&before),
        json!({"id": key_id, "revoked": true}),
    )
    .await?;
    Ok(Json(RevokedKey { revoked: true }))
}

#[utoipa::path(
    post,
    path = "/v1/admin/worker-keys/{key_id}/rotate",
    operation_id = "rotateWorkerKey",
    tag = "admin",
    summary = "Rotate a worker credential with an overlap",
    params(("key_id" = Uuid, Path)),
    request_body = RotateKey,
    responses((status = 200, description = "Successful response", body = CreatedKey))
)]
pub(crate) async fn rotate_worker_key(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(key_id): Path<Uuid>,
    Json(request): Json<RotateKey>,
) -> Result<Json<CreatedKey>, ApiError> {
    require_admin(&caller, AdminAccess::SettingsWrite)?;
    let before = as_worker_key(
        state
            .store
            .get_admin_key(ApiKeyId(key_id))
            .await?
            .ok_or_else(|| ApiError::NotFound("worker key not found".into()))?,
    )?;
    rotate_key_inner(&state, &caller, before, request.overlap_seconds).await
}

// Audit reads.

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct AdminAuditQuery {
    #[serde(default)]
    tenant_id: Option<Uuid>,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    target_type: Option<String>,
    #[serde(default)]
    target_id: Option<String>,
    #[serde(default)]
    actor_principal_id: Option<Uuid>,
    #[serde(default)]
    actor_key_id: Option<Uuid>,
    #[serde(default)]
    reported_actor: Option<String>,
    #[serde(default)]
    after: Option<String>,
    #[serde(default)]
    before: Option<String>,
    #[serde(default)]
    cursor: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
}

#[utoipa::path(
    get,
    path = "/v1/admin/audit",
    operation_id = "listAdminAudit",
    tag = "admin",
    summary = "List admin audit records across tenants",
    params(AdminAuditQuery),
    responses((status = 200, description = "Successful response", body = AdminAuditList))
)]
pub(crate) async fn list_admin_audit(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<AdminAuditQuery>,
) -> Result<Json<AdminAuditList>, ApiError> {
    require_admin(&caller, AdminAccess::AuditRead)?;
    let limit = page_limit(query.limit, 200)?;
    validate_timestamp(query.after.as_deref(), "after")?;
    validate_timestamp(query.before.as_deref(), "before")?;
    let rows = state
        .store
        .list_admin_audit(&AdminAuditFilter {
            tenant_id: query.tenant_id.map(TenantId),
            action: query.action,
            target_type: query.target_type,
            target_id: query.target_id,
            actor_principal_id: query.actor_principal_id.map(PrincipalId),
            actor_key_id: query.actor_key_id.map(ApiKeyId),
            reported_actor: query.reported_actor,
            after: query.after,
            before: query.before,
            cursor: query.cursor,
            limit: limit as i64,
        })
        .await?;
    let (rows, next_cursor) = paginate(rows, limit, |entry| entry.id);
    let items = rows
        .into_iter()
        .map(|entry| {
            let (before, after) =
                crate::admin_privacy::sanitize_audit_details(&entry.details, &entry.target_type);
            AdminAuditItem {
                id: entry.id,
                action: entry.action,
                target_type: entry.target_type,
                target_id: entry.target_id,
                tenant_id: entry.tenant_id.map(|id| id.0),
                actor_principal_id: entry.actor_principal_id.map(|id| id.0),
                actor_key_id: entry.actor_key_id.map(|id| id.0),
                reported_actor: entry.reported_actor,
                before,
                after,
                created_at: entry.created_at,
            }
        })
        .collect();
    Ok(Json(AdminAuditList { items, next_cursor }))
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct AdminModelAuditQuery {
    #[serde(default)]
    tenant_id: Option<Uuid>,
    #[serde(default)]
    app_id: Option<Uuid>,
    #[serde(default)]
    session_id: Option<Uuid>,
    #[serde(default)]
    job_id: Option<Uuid>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    checksum: Option<String>,
    #[serde(default, rename = "override")]
    override_filter: Option<bool>,
    #[serde(default)]
    purpose: Option<String>,
    #[serde(default)]
    after: Option<String>,
    #[serde(default)]
    before: Option<String>,
    #[serde(default)]
    cursor: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
}

#[utoipa::path(
    get,
    path = "/v1/admin/model-audit",
    operation_id = "listAdminModelAudit",
    tag = "admin",
    summary = "List model audit records across tenants",
    params(AdminModelAuditQuery),
    responses((status = 200, description = "Successful response", body = AdminModelAuditList))
)]
pub(crate) async fn list_admin_model_audit(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<AdminModelAuditQuery>,
) -> Result<Json<AdminModelAuditList>, ApiError> {
    require_admin(&caller, AdminAccess::AuditRead)?;
    let limit = page_limit(query.limit, 500)?;
    validate_timestamp(query.after.as_deref(), "after")?;
    validate_timestamp(query.before.as_deref(), "before")?;
    let rows = state
        .store
        .search_model_audit(
            None,
            &sap_store::AuditQuery {
                tenant_id: query.tenant_id.map(TenantId),
                app_id: query.app_id.map(AppId),
                session_id: query.session_id.map(sap_domain::SessionId),
                job_id: query.job_id.map(sap_domain::JobId),
                model_id: query.model,
                model_checksum: query.checksum,
                compliance_overridden: query.override_filter,
                override_reason: None,
                purpose: query.purpose,
                after: query.after,
                before: query.before,
                cursor: query.cursor,
                limit: i64::try_from(limit + 1).unwrap_or(501),
            },
        )
        .await?;
    let (rows, next_cursor) = paginate(rows, limit, |record| record.seq);
    let items = rows
        .into_iter()
        .map(|record| AdminModelAuditItem {
            seq: record.seq,
            id: record.id,
            event_id: record.event_id,
            tenant_id: record.tenant_id.0,
            app_id: record.app_id.0,
            session_id: record.session_id.map(|id| id.0),
            job_id: record.job_id.map(|id| id.0),
            model_id: record.model_id,
            model_version: record.model_version,
            checksum: record.model_checksum,
            purpose: record.purpose,
            compliance: AdminModelAuditCompliance {
                level: record.compliance_level,
                zero_retention: record.zero_retention,
                allow_foreign_residency: record.allow_foreign_residency,
                overridden: record.compliance_overridden,
            },
            parameters: crate::admin_privacy::sanitize_model_audit_parameters(&record.parameters),
            prev_hash: record.prev_hash,
            record_hash: record.record_hash,
            created_at: record.created_at,
        })
        .collect();
    Ok(Json(AdminModelAuditList { items, next_cursor }))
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

// Keep the generic admin action check available for the OpenAPI route.
#[allow(dead_code)]
fn _admin_action(caller: &Caller) -> Result<(), crate::auth::AuthError> {
    caller.require(Action::Admin)
}
