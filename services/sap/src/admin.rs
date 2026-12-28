//! Sysadmin bootstrap and audited administrative API.

use axum::Json;
use axum::extract::{Path, State};
use sap_domain::{ApiKeyId, AppId, PrincipalId, TenantId};
use sap_store::Store;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{Action, AuthCaller, generate_api_key, hash_credential, valid_scope};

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

#[derive(Deserialize)]
pub(crate) struct CreateTenant {
    name: String,
}

pub(crate) async fn create_tenant(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Json(request): Json<CreateTenant>,
) -> Result<Json<Value>, ApiError> {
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
    Ok(Json(json!({"id": id})))
}

#[derive(Deserialize)]
pub(crate) struct CreateApp {
    tenant_id: TenantId,
    name: String,
}

pub(crate) async fn create_app(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Json(request): Json<CreateApp>,
) -> Result<Json<Value>, ApiError> {
    caller.require(Action::Admin)?;
    let id = AppId::new();
    let principal_id = state
        .store
        .create_app(id, request.tenant_id, &request.name)
        .await?;
    state
        .store
        .audit(
            caller.principal_id,
            "app.create",
            "app",
            &id.to_string(),
            json!({"tenant_id": request.tenant_id, "name": request.name,
                   "principal_id": principal_id}),
        )
        .await?;
    Ok(Json(json!({"id": id, "principal_id": principal_id})))
}

#[derive(Deserialize)]
pub(crate) struct CreateKey {
    role: String,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(default)]
    expires_at: Option<String>,
}

pub(crate) async fn create_app_key(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
    Json(request): Json<CreateKey>,
) -> Result<Json<Value>, ApiError> {
    caller.require(Action::Admin)?;
    validate_key_request(&request)?;
    let app_id = AppId(app_id);
    let principal_id = state
        .store
        .app_principal(app_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("app not found".into()))?;
    let (key_id, secret) = issue_key(
        &state.store,
        principal_id,
        &request.role,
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
            json!({"app_id": app_id, "role": request.role, "scopes": request.scopes,
                   "expires_at": request.expires_at}),
        )
        .await?;
    Ok(Json(json!({"id": key_id, "key": secret})))
}

fn validate_key_request(request: &CreateKey) -> Result<(), ApiError> {
    if !matches!(request.role.as_str(), "member" | "viewer") {
        return Err(ApiError::BadRequest(
            "app key role must be member or viewer".into(),
        ));
    }
    if request.scopes.iter().any(|scope| !valid_scope(scope)) {
        return Err(ApiError::BadRequest("unknown scope".into()));
    }
    if request.role == "viewer" && !request.scopes.is_empty() {
        return Err(ApiError::BadRequest(
            "viewer keys do not take scopes".into(),
        ));
    }
    Ok(())
}

pub(crate) async fn revoke_key(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(key_id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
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
    Ok(Json(json!({"revoked": true})))
}

#[derive(Deserialize)]
pub(crate) struct AllowDestination {
    name: String,
}

pub(crate) async fn allow_destination(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
    Json(request): Json<AllowDestination>,
) -> Result<Json<Value>, ApiError> {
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
    Ok(Json(json!({"allowed": true})))
}

#[derive(Deserialize)]
pub(crate) struct AllowSpeakerSource {
    name: String,
}

pub(crate) async fn allow_speaker_source(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(app_id): Path<Uuid>,
    Json(request): Json<AllowSpeakerSource>,
) -> Result<Json<Value>, ApiError> {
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
    Ok(Json(json!({"allowed": true})))
}

#[derive(Deserialize)]
pub(crate) struct BindOidc {
    app_id: AppId,
    issuer: String,
    subject: String,
    role: String,
    #[serde(default)]
    scopes: Vec<String>,
}

pub(crate) async fn bind_oidc(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Json(request): Json<BindOidc>,
) -> Result<Json<Value>, ApiError> {
    caller.require(Action::Admin)?;
    let key_request = CreateKey {
        role: request.role.clone(),
        scopes: request.scopes.clone(),
        expires_at: None,
    };
    validate_key_request(&key_request)?;
    let principal_id = state
        .store
        .app_principal(request.app_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("app not found".into()))?;
    state
        .store
        .create_oidc_identity(
            &request.issuer,
            &request.subject,
            principal_id,
            &request.role,
            &request.scopes,
        )
        .await?;
    state
        .store
        .audit(
            caller.principal_id,
            "oidc.bind",
            "app",
            &request.app_id.to_string(),
            json!({"issuer": request.issuer, "subject": request.subject,
                   "role": request.role, "scopes": request.scopes}),
        )
        .await?;
    Ok(Json(json!({"principal_id": principal_id})))
}

#[derive(Deserialize)]
pub(crate) struct SetQuota {
    tenant_id: TenantId,
    #[serde(default)]
    app_id: Option<AppId>,
    #[serde(default)]
    user_ref: Option<String>,
    dimension: String,
    limit_value: i64,
}

pub(crate) async fn set_quota(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Json(request): Json<SetQuota>,
) -> Result<Json<Value>, ApiError> {
    caller.require(Action::Admin)?;
    if !crate::quotas::valid_dimension(&request.dimension) || request.limit_value < -1 {
        return Err(ApiError::BadRequest("invalid quota policy".into()));
    }
    let (scope_kind, scope_id) = match (&request.user_ref, request.app_id) {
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
        (None, None) => ("tenant", request.tenant_id.to_string()),
    };
    state
        .store
        .set_quota_policy(
            request.tenant_id,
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
            json!({"tenant_id": request.tenant_id, "dimension": request.dimension,
                   "limit_value": request.limit_value}),
        )
        .await?;
    Ok(Json(json!({"updated": true})))
}

pub(crate) async fn create_worker_key(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
) -> Result<Json<Value>, ApiError> {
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
    Ok(Json(json!({"id": key_id, "key": secret})))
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
