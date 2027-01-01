//! Deployment-configured tenant sign-up, invites, pending approval, and notifications.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use axum::Json;
use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use chrono::{Duration as ChronoDuration, Utc};
use rust_decimal::Decimal;
use sap_domain::{ApiKeyId, TenantId, TenantState};
use sap_processing::ComplianceLevel;
use sap_store::{
    NewSignupCredential, NewTenantInvite, OpenSignupPolicy, SignupCompletion, SignupPresets,
    StoreError, TenantInviteRecord, generate_email_token,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{AdminAccess, AuthCaller, Caller, all_scopes, generate_api_key, hash_credential};
use crate::config::{MAX_INVITE_TTL_SECONDS, MIN_INVITE_TTL_SECONDS, SignupConfig, SignupMode};
use crate::email_messages::{
    EmailMessageError, enqueue_signup_verification_tx, enqueue_tenant_invite_tx,
};
use crate::wire::TenantInfo;
use sap_store::normalize_email_address;

/// Public sign-up request.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateSignupRequest {
    /// Requested tenant display name.
    pub tenant_name: String,
    /// Email address to verify before activation or credential release.
    pub email: String,
    /// Single-use admin invite token for invite mode.
    #[serde(default)]
    pub invite_token: Option<String>,
}

/// Public sign-up credential recovery request.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecoverSignupRequest {
    /// Email address previously used for sign-up.
    pub email: String,
}

/// Uniform accepted response for public sign-up requests.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct SignupAccepted {
    /// Always true for a well-formed request.
    pub accepted: bool,
}

/// Public sign-up mode options.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct SignupOptions {
    /// `invite`, `approval`, `open`, or `closed`.
    pub mode: String,
    /// Whether an invite token is required to start sign-up.
    pub invite_required: bool,
}

/// Show-once tenant credential returned after email verification.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct SignupCredential {
    /// Tenant identifier.
    pub tenant_id: Uuid,
    /// API key identifier.
    pub id: Uuid,
    /// Principal owning the key.
    pub principal_id: Uuid,
    /// One-time secret value; the server stores only its hash.
    pub key: String,
    /// Granted tenant administrator scopes.
    pub scopes: Vec<String>,
}

/// Result of completing a verified sign-up request.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct SignupVerificationOutcome {
    /// `active`, `pending`, or `unavailable`.
    pub status: String,
    /// Tenant identifier, when a tenant exists.
    #[schema(required = true)]
    pub tenant_id: Option<Uuid>,
}

/// Request to create an admin tenant invitation.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateTenantInviteRequest {
    /// Invited email address; never returned by admin APIs.
    pub email: String,
    /// Optional invite lifetime in seconds.
    #[serde(default)]
    pub expires_in_seconds: Option<u64>,
    /// Optional preset tenant quota limits.
    #[serde(default)]
    pub limits: Option<BTreeMap<String, i64>>,
    /// Optional preset admin spend limit in USD.
    #[serde(default)]
    pub spend_limit_usd: Option<String>,
    /// Optional preset tenant markup in basis points.
    #[serde(default)]
    pub markup_bps: Option<i32>,
    /// Optional preset compliance level.
    #[serde(default)]
    pub compliance_level: Option<String>,
}

/// Admin-visible invite metadata without address or token.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct TenantInviteInfo {
    /// Invite identifier.
    pub id: Uuid,
    /// `active`, `expired`, `revoked`, or `consumed`.
    pub status: String,
    /// Preset quota limits.
    pub preset_limits: BTreeMap<String, i64>,
    /// Preset admin spend limit in USD.
    #[schema(required = true)]
    pub preset_spend_limit_usd: Option<String>,
    /// Preset markup in basis points.
    #[schema(required = true)]
    pub preset_markup_bps: Option<i32>,
    /// Preset compliance level.
    #[schema(required = true)]
    pub preset_compliance_level: Option<String>,
    /// Expiry timestamp.
    pub expires_at: String,
    /// Revocation timestamp, when revoked.
    #[schema(required = true)]
    pub revoked_at: Option<String>,
    /// Consumption timestamp, when consumed.
    #[schema(required = true)]
    pub consumed_at: Option<String>,
    /// Tenant created by the invite, when consumed.
    #[schema(required = true)]
    pub consumed_tenant_id: Option<Uuid>,
    /// Creation timestamp.
    pub created_at: String,
}

/// Response for a freshly created admin invite; includes the show-once token.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct CreatedTenantInvite {
    /// Invite metadata.
    pub invite: TenantInviteInfo,
    /// Single-use invite token; returned once.
    pub token: String,
}

/// Paginated admin invite list.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct TenantInviteList {
    /// Invites in id order.
    pub invites: Vec<TenantInviteInfo>,
    /// Cursor for the next page, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub next_cursor: Option<Uuid>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ListTenantInvitesQuery {
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    cursor: Option<Uuid>,
}

/// Extracts the direct client source address when connect info is available.
pub(crate) struct SignupSource(pub String);

impl<S> FromRequestParts<S> for SignupSource
where
    S: Send + Sync,
{
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let source = parts
            .extensions
            .get::<axum::extract::ConnectInfo<SocketAddr>>()
            .map(|axum::extract::ConnectInfo(address)| address.ip().to_string())
            .unwrap_or_else(|| "unknown".into());
        Ok(Self(source))
    }
}

fn require_admin(caller: &Caller, access: AdminAccess) -> Result<(), ApiError> {
    caller.require_admin(access).map_err(Into::into)
}

fn invite_info(record: TenantInviteRecord) -> TenantInviteInfo {
    let status = if record.revoked_at.is_some() {
        "revoked"
    } else if record.consumed_at.is_some() {
        "consumed"
    } else if record.expired {
        "expired"
    } else {
        "active"
    };
    TenantInviteInfo {
        id: record.id,
        status: status.into(),
        preset_limits: record.preset_limits,
        preset_spend_limit_usd: record
            .preset_spend_limit_usd
            .map(|value| value.normalize().to_string()),
        preset_markup_bps: record.preset_markup_bps,
        preset_compliance_level: record.preset_compliance_level,
        expires_at: record.expires_at,
        revoked_at: record.revoked_at,
        consumed_at: record.consumed_at,
        consumed_tenant_id: record.consumed_tenant_id.map(|id| id.0),
        created_at: record.created_at,
    }
}

fn tenant_info(record: sap_store::TenantRecord) -> TenantInfo {
    TenantInfo {
        id: record.id.0,
        name: record.name,
        state: record.state,
        created_at: record.created_at,
        updated_at: record.updated_at,
    }
}

async fn signup_config(state: &AppState) -> SignupConfig {
    let document = state.settings.effective_document_for(state).await;
    SignupConfig::from_document(&document)
}

async fn consume_signup_limits_tx(
    state: &AppState,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    source: &str,
    address_hash: &str,
    config: &SignupConfig,
) -> Result<bool, ApiError> {
    for (key, limit) in [
        (
            format!("source:{}", source.chars().take(128).collect::<String>()),
            config.rate_limit_per_hour,
        ),
        (
            format!("address:{address_hash}"),
            config.address_rate_limit_per_hour,
        ),
        (
            "deployment".to_owned(),
            config.deployment_rate_limit_per_hour,
        ),
    ] {
        if !state
            .store
            .consume_signup_rate_limit_tx(tx, &key, limit)
            .await?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Public sign-up endpoint. Responses are uniform regardless of address or invite existence.
#[utoipa::path(
    post,
    path = "/v1/signup",
    operation_id = "startSignup",
    tag = "signup",
    summary = "Start a tenant sign-up or resend a sign-up verification email",
    request_body = CreateSignupRequest,
    responses(
        (status = 202, description = "Accepted uniformly", body = SignupAccepted),
        (status = 403, description = "Sign-up is closed"),
        (status = 429, description = "Rate limited")
    )
)]
pub(crate) async fn start_signup(
    State(state): State<AppState>,
    SignupSource(source): SignupSource,
    Json(request): Json<CreateSignupRequest>,
) -> Result<(StatusCode, Json<SignupAccepted>), ApiError> {
    let config = signup_config(&state).await;
    if config.mode == SignupMode::Closed {
        return Err(ApiError::ForbiddenMessage("signup_closed".into()));
    }
    let tenant_name = request.tenant_name.trim();
    if tenant_name.is_empty() || tenant_name.chars().count() > 200 {
        return Err(ApiError::BadRequest(
            "tenant name must contain 1 to 200 characters".into(),
        ));
    }
    let normalized = normalize_email_address(&request.email)
        .map_err(|_| ApiError::BadRequest("invalid email address".into()))?;
    let runtime = state
        .email
        .as_deref()
        .ok_or_else(|| ApiError::Unavailable("email is not configured".into()))?;
    let email_config = &runtime.config.messages;
    let address_hash = state.store.email_address_hash(&normalized)?;
    let mut tx = state
        .store
        .pool()
        .begin()
        .await
        .map_err(StoreError::Database)?;
    if !consume_signup_limits_tx(&state, &mut tx, &source, &address_hash, &config).await? {
        tx.rollback().await.map_err(StoreError::Database)?;
        return Err(ApiError::RateLimited);
    }
    if state.store.is_email_suppressed(&normalized).await? {
        tx.commit().await.map_err(StoreError::Database)?;
        return Ok((
            StatusCode::ACCEPTED,
            Json(SignupAccepted { accepted: true }),
        ));
    }

    let existing = state
        .store
        .find_signup_request_by_address_hash_tx(&mut tx, &address_hash)
        .await?;
    if let Some(existing) = existing {
        if existing.status == "rejected" {
            tx.commit().await.map_err(StoreError::Database)?;
            return Ok((
                StatusCode::ACCEPTED,
                Json(SignupAccepted { accepted: true }),
            ));
        }
        if let Some(id) = enqueue_signup_verification_tx(
            &state.store,
            email_config,
            &mut tx,
            existing.id,
            &normalized,
            &address_hash,
            false,
        )
        .await?
        {
            let _ = id;
        }
        tx.commit().await.map_err(StoreError::Database)?;
        let _ = state
            .store
            .record_signup_audit(
                existing.tenant_id,
                "signup.verification_requested",
                "signup_request",
                &existing.id.to_string(),
                json!({"mode": existing.mode, "recovery": true}),
            )
            .await;
        return Ok((
            StatusCode::ACCEPTED,
            Json(SignupAccepted { accepted: true }),
        ));
    }

    let invite_id = if config.mode == SignupMode::Invite {
        let token = request
            .invite_token
            .as_deref()
            .filter(|token| sap_store::valid_email_token(token));
        let Some(token) = token else {
            tx.commit().await.map_err(StoreError::Database)?;
            let _ = state
                .store
                .record_signup_audit(
                    None,
                    "signup.request_ignored",
                    "signup",
                    "deployment",
                    json!({"mode": "invite", "reason": "invalid_invite"}),
                )
                .await;
            return Ok((
                StatusCode::ACCEPTED,
                Json(SignupAccepted { accepted: true }),
            ));
        };
        let Some(invite) = state
            .store
            .find_usable_invite_tx(&mut tx, token, &address_hash)
            .await?
        else {
            tx.commit().await.map_err(StoreError::Database)?;
            let _ = state
                .store
                .record_signup_audit(
                    None,
                    "signup.request_ignored",
                    "signup",
                    "deployment",
                    json!({"mode": "invite", "reason": "invalid_invite"}),
                )
                .await;
            return Ok((
                StatusCode::ACCEPTED,
                Json(SignupAccepted { accepted: true }),
            ));
        };
        Some(invite.id)
    } else {
        None
    };

    let signup_id = Uuid::now_v7();
    let record = match state
        .store
        .create_signup_request_tx(
            &mut tx,
            signup_id,
            config.mode.as_str(),
            invite_id,
            tenant_name,
            &normalized,
        )
        .await
    {
        Ok(record) => record,
        Err(StoreError::Conflict(_)) => {
            tx.rollback().await.map_err(StoreError::Database)?;
            return Ok((
                StatusCode::ACCEPTED,
                Json(SignupAccepted { accepted: true }),
            ));
        }
        Err(error) => return Err(error.into()),
    };
    match enqueue_signup_verification_tx(
        &state.store,
        email_config,
        &mut tx,
        record.id,
        &normalized,
        &address_hash,
        false,
    )
    .await
    {
        Ok(_) => {}
        Err(EmailMessageError::Store(StoreError::Conflict(_))) => {
            tx.commit().await.map_err(StoreError::Database)?;
            return Ok((
                StatusCode::ACCEPTED,
                Json(SignupAccepted { accepted: true }),
            ));
        }
        Err(error) => {
            tx.rollback().await.map_err(StoreError::Database)?;
            return Err(ApiError::Unavailable(error.to_string()));
        }
    }
    tx.commit().await.map_err(StoreError::Database)?;
    let _ = state
        .store
        .record_signup_audit(
            None,
            "signup.requested",
            "signup_request",
            &record.id.to_string(),
            json!({
                "mode": config.mode.as_str(),
                "invite_id": invite_id,
            }),
        )
        .await;
    Ok((
        StatusCode::ACCEPTED,
        Json(SignupAccepted { accepted: true }),
    ))
}

/// Public credential recovery endpoint; responses are uniform for every address.
#[utoipa::path(
    post,
    path = "/v1/signup/recover",
    operation_id = "recoverSignup",
    tag = "signup",
    summary = "Re-verify a sign-up email to recover a lost credential response",
    request_body = RecoverSignupRequest,
    responses(
        (status = 202, description = "Accepted uniformly", body = SignupAccepted),
        (status = 429, description = "Rate limited")
    )
)]
pub(crate) async fn recover_signup(
    State(state): State<AppState>,
    SignupSource(source): SignupSource,
    Json(request): Json<RecoverSignupRequest>,
) -> Result<(StatusCode, Json<SignupAccepted>), ApiError> {
    let normalized = normalize_email_address(&request.email)
        .map_err(|_| ApiError::BadRequest("invalid email address".into()))?;
    let runtime = state
        .email
        .as_deref()
        .ok_or_else(|| ApiError::Unavailable("email is not configured".into()))?;
    let email_config = &runtime.config.messages;
    let config = signup_config(&state).await;
    let address_hash = state.store.email_address_hash(&normalized)?;
    let mut tx = state
        .store
        .pool()
        .begin()
        .await
        .map_err(StoreError::Database)?;
    if !consume_signup_limits_tx(&state, &mut tx, &source, &address_hash, &config).await? {
        tx.rollback().await.map_err(StoreError::Database)?;
        return Err(ApiError::RateLimited);
    }
    if state.store.is_email_suppressed(&normalized).await? {
        tx.commit().await.map_err(StoreError::Database)?;
        return Ok((
            StatusCode::ACCEPTED,
            Json(SignupAccepted { accepted: true }),
        ));
    }
    if let Some(existing) = state
        .store
        .find_signup_request_by_address_hash_tx(&mut tx, &address_hash)
        .await?
        && existing.status != "rejected"
    {
        match enqueue_signup_verification_tx(
            &state.store,
            email_config,
            &mut tx,
            existing.id,
            &normalized,
            &address_hash,
            false,
        )
        .await
        {
            Ok(_) => {}
            Err(EmailMessageError::Store(StoreError::Conflict(_))) => {}
            Err(error) => {
                tx.rollback().await.map_err(StoreError::Database)?;
                return Err(ApiError::Unavailable(error.to_string()));
            }
        }
        tx.commit().await.map_err(StoreError::Database)?;
        let _ = state
            .store
            .record_signup_audit(
                existing.tenant_id,
                "signup.recovery_requested",
                "signup_request",
                &existing.id.to_string(),
                json!({"mode": existing.mode}),
            )
            .await;
        return Ok((
            StatusCode::ACCEPTED,
            Json(SignupAccepted { accepted: true }),
        ));
    }
    tx.commit().await.map_err(StoreError::Database)?;
    Ok((
        StatusCode::ACCEPTED,
        Json(SignupAccepted { accepted: true }),
    ))
}

/// Returns the deployment sign-up mode for panel rendering.
#[utoipa::path(
    get,
    path = "/v1/signup",
    operation_id = "getSignupOptions",
    tag = "signup",
    summary = "Get public tenant sign-up mode options",
    responses((status = 200, description = "Successful response", body = SignupOptions))
)]
pub(crate) async fn signup_options(State(state): State<AppState>) -> Json<SignupOptions> {
    let config = signup_config(&state).await;
    Json(SignupOptions {
        mode: config.mode.as_str().into(),
        invite_required: config.mode == SignupMode::Invite,
    })
}

/// Completes a verified sign-up request and returns the first credential once.
pub(crate) async fn complete_signup_verification(
    state: &AppState,
    signup_id: Uuid,
) -> Result<(SignupVerificationOutcome, Option<SignupCredential>), ApiError> {
    let config = signup_config(state).await;
    let open_policy = OpenSignupPolicy {
        cap: config.open_cap,
        presets: SignupPresets {
            limits: config.open_limit_map(),
            admin_spend_limit_usd: config.open_spend_limit(),
            markup_bps: None,
            compliance_level: None,
        },
    };
    let key_id = ApiKeyId::new();
    let secret = generate_api_key("sapk_");
    // First sign-up credentials may grant app scopes to their own apps.
    let mut scopes: Vec<String> = all_scopes().into_iter().collect();
    scopes.sort();
    let credential = NewSignupCredential {
        key_id,
        secret_hash: hash_credential(&secret),
        scopes: scopes.clone(),
    };
    let mut tx = state
        .store
        .pool()
        .begin()
        .await
        .map_err(StoreError::Database)?;
    let outcome = state
        .store
        .complete_signup_tx(&mut tx, signup_id, &credential, &open_policy)
        .await?;
    match outcome {
        SignupCompletion::Active {
            tenant_id,
            mode,
            new_tenant,
            invite_id,
            principal_id,
        } => {
            tx.commit().await.map_err(StoreError::Database)?;
            if new_tenant {
                notify_new_signup(
                    state,
                    signup_id,
                    tenant_id,
                    &mode,
                    TenantState::Active.as_str(),
                )
                .await;
            }
            let _ = invite_id;
            Ok((
                SignupVerificationOutcome {
                    status: "active".into(),
                    tenant_id: Some(tenant_id.0),
                },
                Some(SignupCredential {
                    tenant_id: tenant_id.0,
                    id: key_id.0,
                    principal_id: principal_id.0,
                    key: secret,
                    scopes,
                }),
            ))
        }
        SignupCompletion::Pending {
            tenant_id,
            mode,
            new_tenant,
        } => {
            tx.commit().await.map_err(StoreError::Database)?;
            if new_tenant {
                notify_new_signup(
                    state,
                    signup_id,
                    tenant_id,
                    &mode,
                    TenantState::Pending.as_str(),
                )
                .await;
            }
            Ok((
                SignupVerificationOutcome {
                    status: "pending".into(),
                    tenant_id: Some(tenant_id.0),
                },
                None,
            ))
        }
        SignupCompletion::InvalidInvite
        | SignupCompletion::CapReached
        | SignupCompletion::Rejected
        | SignupCompletion::NotFound => {
            tx.rollback().await.map_err(StoreError::Database)?;
            let reason = match outcome {
                SignupCompletion::InvalidInvite => "invalid_invite",
                SignupCompletion::CapReached => "cap_reached",
                SignupCompletion::Rejected => "rejected",
                _ => "not_found",
            };
            let _ = state
                .store
                .record_signup_audit(
                    None,
                    "signup.completion_failed",
                    "signup_request",
                    &signup_id.to_string(),
                    json!({"reason": reason}),
                )
                .await;
            Err(ApiError::BadRequest(
                "invalid or expired verification link".into(),
            ))
        }
    }
}

async fn notify_new_signup(
    state: &AppState,
    signup_id: Uuid,
    tenant_id: TenantId,
    mode: &str,
    tenant_state: &str,
) {
    let tenant_name = state
        .store
        .get_tenant(tenant_id)
        .await
        .ok()
        .flatten()
        .map(|tenant| tenant.name);
    let event = if tenant_state == TenantState::Pending.as_str() {
        "signup.pending"
    } else {
        "signup.completed"
    };
    let payload = json!({
        "event": event,
        "signup_id": signup_id,
        "tenant_id": tenant_id.0,
        "tenant_name": tenant_name,
        "mode": mode,
        "state": tenant_state,
    });
    if let Some(runtime) = state.email.as_ref()
        && let Err(error) =
            crate::email_messages::send_admin_signup_waiting(&state.store, &runtime.config.messages)
                .await
    {
        tracing::warn!(%error, "failed to enqueue admin sign-up notification email");
    }
    let config = signup_config(state).await;
    if let Some(url) = config.admin_webhook_url.as_deref() {
        let client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
        {
            Ok(client) => client,
            Err(error) => {
                tracing::warn!(%error, "failed to build sign-up notification webhook client");
                return;
            }
        };
        match client.post(url).json(&payload).send().await {
            Ok(response) if response.status().is_success() => {}
            Ok(response) => {
                tracing::warn!(
                    status = %response.status(),
                    "sign-up admin webhook returned unsuccessful status"
                );
            }
            Err(error) => {
                tracing::warn!(%error, "sign-up admin webhook notification failed");
            }
        }
    }
}

/// Creates a single-use admin invitation with optional presets and sends its email.
#[utoipa::path(
    post,
    path = "/v1/admin/tenant-invites",
    operation_id = "createTenantInvite",
    tag = "admin",
    summary = "Create a single-use tenant invitation",
    request_body = CreateTenantInviteRequest,
    responses((status = 200, description = "Successful response", body = CreatedTenantInvite))
)]
pub(crate) async fn create_tenant_invite(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Json(request): Json<CreateTenantInviteRequest>,
) -> Result<Json<CreatedTenantInvite>, ApiError> {
    require_admin(&caller, AdminAccess::TenantsWrite)?;
    let normalized = normalize_email_address(&request.email)
        .map_err(|_| ApiError::BadRequest("invalid email address".into()))?;
    let config = signup_config(&state).await;
    let ttl = request
        .expires_in_seconds
        .unwrap_or(config.invite_ttl_seconds);
    if !(MIN_INVITE_TTL_SECONDS..=MAX_INVITE_TTL_SECONDS).contains(&ttl) {
        return Err(ApiError::BadRequest(format!(
            "expires_in_seconds must be between {MIN_INVITE_TTL_SECONDS} and {MAX_INVITE_TTL_SECONDS}"
        )));
    }
    let limits = request.limits.unwrap_or_default();
    for (dimension, limit) in &limits {
        if !crate::quotas::valid_dimension(dimension) {
            return Err(ApiError::BadRequest(format!(
                "unknown quota dimension '{dimension}'"
            )));
        }
        if *limit < -1 {
            return Err(ApiError::BadRequest(format!(
                "limit for '{dimension}' must be -1 or greater"
            )));
        }
    }
    let spend_limit = request
        .spend_limit_usd
        .as_deref()
        .map(|value| {
            let parsed = sap_domain::cost::parse_decimal(value.trim()).map_err(|error| {
                ApiError::BadRequest(format!("invalid spend_limit_usd: {error}"))
            })?;
            if parsed < Decimal::ZERO {
                return Err(ApiError::BadRequest(
                    "spend_limit_usd must not be negative".into(),
                ));
            }
            Ok(parsed)
        })
        .transpose()?;
    if let Some(markup) = request.markup_bps
        && !(0..=100_000).contains(&markup)
    {
        return Err(ApiError::BadRequest(
            "markup_bps must be between 0 and 100000".into(),
        ));
    }
    let compliance_level = match request.compliance_level.as_deref() {
        Some(value) => Some(
            ComplianceLevel::parse(value)
                .map_err(|error| ApiError::BadRequest(error.to_string()))?,
        ),
        None => None,
    };
    if let Some(level) = compliance_level {
        let deployment = state.compliance.effective_settings().await;
        if level > deployment.loosest_level {
            return Err(ApiError::BadRequest(format!(
                "compliance level '{level}' is looser than the deployment ceiling '{}'",
                deployment.loosest_level
            )));
        }
    }
    let token = generate_email_token();
    let id = Uuid::now_v7();
    let expires_at = Utc::now()
        + ChronoDuration::seconds(
            i64::try_from(ttl)
                .map_err(|_| ApiError::BadRequest("expires_in_seconds is too large".into()))?,
        );
    let mut tx = state
        .store
        .pool()
        .begin()
        .await
        .map_err(StoreError::Database)?;
    let record = state
        .store
        .create_tenant_invite_tx(
            &mut tx,
            &NewTenantInvite {
                id,
                token: &token,
                recipient: &normalized,
                preset_limits: limits,
                preset_spend_limit_usd: spend_limit,
                preset_markup_bps: request.markup_bps,
                preset_compliance_level: compliance_level.map(|level| level.as_str().to_owned()),
                expires_at,
                created_by_principal_id: Some(caller.principal_id),
                created_by_key_id: caller.credential_id,
            },
        )
        .await?;
    if let Some(runtime) = state.email.as_deref()
        && !state.store.is_email_suppressed(&normalized).await?
    {
        enqueue_tenant_invite_tx(
            &state.store,
            &runtime.config.messages,
            &mut tx,
            &normalized,
            &token,
        )
        .await
        .map_err(|error| match error {
            EmailMessageError::Configuration(message) | EmailMessageError::Validation(message) => {
                ApiError::BadRequest(message)
            }
            EmailMessageError::Store(error) => ApiError::from(error),
        })?;
    }
    tx.commit().await.map_err(StoreError::Database)?;
    let info = invite_info(record);
    state
        .store
        .record_admin_audit(&sap_store::NewAdminAudit {
            actor_principal_id: caller.principal_id,
            actor_key_id: caller.credential_id,
            reported_actor: caller.reported_actor.clone(),
            tenant_id: None,
            action: "tenant_invite.create".into(),
            target_type: "tenant_invite".into(),
            target_id: id.to_string(),
            details: json!({
                "id": id,
                "expires_at": info.expires_at,
                "preset_limits": info.preset_limits,
                "preset_spend_limit_usd": info.preset_spend_limit_usd,
                "preset_markup_bps": info.preset_markup_bps,
                "preset_compliance_level": info.preset_compliance_level,
            }),
        })
        .await?;
    Ok(Json(CreatedTenantInvite {
        invite: info,
        token,
    }))
}

/// Lists admin invitations without addresses or tokens.
#[utoipa::path(
    get,
    path = "/v1/admin/tenant-invites",
    operation_id = "listTenantInvites",
    tag = "admin",
    summary = "List tenant invitations",
    params(ListTenantInvitesQuery),
    responses((status = 200, description = "Successful response", body = TenantInviteList))
)]
pub(crate) async fn list_tenant_invites(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<ListTenantInvitesQuery>,
) -> Result<Json<TenantInviteList>, ApiError> {
    require_admin(&caller, AdminAccess::TenantsRead)?;
    let limit = query.limit.unwrap_or(100);
    if !(1..=200).contains(&limit) {
        return Err(ApiError::BadRequest(
            "limit must be between 1 and 200".into(),
        ));
    }
    let limit = usize::try_from(limit).unwrap_or(100);
    let mut rows = state
        .store
        .list_tenant_invites(query.cursor, limit as i64)
        .await?;
    let has_more = rows.len() > limit;
    if has_more {
        rows.truncate(limit);
    }
    let next_cursor = if has_more {
        rows.last().map(|row| row.id)
    } else {
        None
    };
    Ok(Json(TenantInviteList {
        invites: rows.into_iter().map(invite_info).collect(),
        next_cursor,
    }))
}

/// Revokes an unconsumed admin invitation.
#[utoipa::path(
    delete,
    path = "/v1/admin/tenant-invites/{invite_id}",
    operation_id = "revokeTenantInvite",
    tag = "admin",
    summary = "Revoke a tenant invitation",
    params(("invite_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = TenantInviteInfo))
)]
pub(crate) async fn revoke_tenant_invite(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(invite_id): Path<Uuid>,
) -> Result<Json<TenantInviteInfo>, ApiError> {
    require_admin(&caller, AdminAccess::TenantsWrite)?;
    let record = state.store.revoke_tenant_invite(invite_id).await?;
    state
        .store
        .record_admin_audit(&sap_store::NewAdminAudit {
            actor_principal_id: caller.principal_id,
            actor_key_id: caller.credential_id,
            reported_actor: caller.reported_actor.clone(),
            tenant_id: None,
            action: "tenant_invite.revoke".into(),
            target_type: "tenant_invite".into(),
            target_id: invite_id.to_string(),
            details: json!({"id": invite_id, "revoked_at": record.revoked_at}),
        })
        .await?;
    Ok(Json(invite_info(record)))
}

/// Approves a pending sign-up tenant and activates it.
#[utoipa::path(
    post,
    path = "/v1/admin/tenants/{tenant_id}/approve",
    operation_id = "approveTenantSignup",
    tag = "admin",
    summary = "Approve a pending tenant sign-up",
    params(("tenant_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = TenantInfo))
)]
pub(crate) async fn approve_pending_tenant(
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
    if before.state != TenantState::Pending {
        return Err(ApiError::Conflict("tenant is not pending approval".into()));
    }
    let tenant = state
        .store
        .set_tenant_state(id, TenantState::Active)
        .await?;
    state
        .store
        .record_admin_audit(&sap_store::NewAdminAudit {
            actor_principal_id: caller.principal_id,
            actor_key_id: caller.credential_id,
            reported_actor: caller.reported_actor.clone(),
            tenant_id: Some(id),
            action: "tenant.signup.approve".into(),
            target_type: "tenant".into(),
            target_id: id.to_string(),
            details: json!({
                "before": {"state": before.state},
                "after": {"state": tenant.state},
            }),
        })
        .await?;
    after_tenant_activated(&state, id).await;
    Ok(Json(tenant_info(tenant)))
}

/// Rejects a pending sign-up tenant.
#[utoipa::path(
    post,
    path = "/v1/admin/tenants/{tenant_id}/reject",
    operation_id = "rejectTenantSignup",
    tag = "admin",
    summary = "Reject a pending tenant sign-up",
    params(("tenant_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = TenantInfo))
)]
pub(crate) async fn reject_pending_tenant(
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
    if before.state != TenantState::Pending {
        return Err(ApiError::Conflict("tenant is not pending approval".into()));
    }
    let tenant = state
        .store
        .set_tenant_state(id, TenantState::Rejected)
        .await?;
    let request = state.store.mark_signup_rejected(id).await?;
    state
        .store
        .record_admin_audit(&sap_store::NewAdminAudit {
            actor_principal_id: caller.principal_id,
            actor_key_id: caller.credential_id,
            reported_actor: caller.reported_actor.clone(),
            tenant_id: Some(id),
            action: "tenant.signup.reject".into(),
            target_type: "tenant".into(),
            target_id: id.to_string(),
            details: json!({
                "before": {"state": before.state},
                "after": {"state": tenant.state},
            }),
        })
        .await?;
    if let Some(request) = request
        && let Some(runtime) = state.email.as_ref()
        && let Err(error) = crate::email_messages::send_signup_rejected(
            &state.store,
            &runtime.config.messages,
            Some(id),
            &request.address,
            None,
        )
        .await
    {
        tracing::warn!(%error, "failed to enqueue sign-up rejection email");
    }
    Ok(Json(tenant_info(tenant)))
}

/// Sends the rejected email when an existing admin state update rejects a pending sign-up.
pub(crate) async fn after_tenant_rejected(state: &AppState, tenant_id: TenantId) {
    match state.store.mark_signup_rejected(tenant_id).await {
        Ok(Some(request)) => {
            if let Some(runtime) = state.email.as_ref()
                && let Err(error) = crate::email_messages::send_signup_rejected(
                    &state.store,
                    &runtime.config.messages,
                    Some(tenant_id),
                    &request.address,
                    None,
                )
                .await
            {
                tracing::warn!(%error, "failed to enqueue sign-up rejection email");
            }
        }
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(%error, "failed to update sign-up rejection state");
        }
    }
}

/// Sends the approved email when an existing admin activation fulfills a pending sign-up.
pub(crate) async fn after_tenant_activated(state: &AppState, tenant_id: TenantId) {
    match state.store.mark_signup_tenant_approved(tenant_id).await {
        Ok(Some(request)) => {
            if let Some(runtime) = state.email.as_ref()
                && let Err(error) = crate::email_messages::send_signup_approved(
                    &state.store,
                    &runtime.config.messages,
                    Some(tenant_id),
                    &request.address,
                    None,
                )
                .await
            {
                tracing::warn!(%error, "failed to enqueue sign-up approval email");
            }
        }
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(%error, "failed to update sign-up approval state");
        }
    }
}
