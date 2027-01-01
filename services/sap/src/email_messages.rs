//! Email contacts, fixed message enqueue seams, panel messaging, verification
//! links, and unsubscribe endpoints.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use sap_domain::TenantId;
use sap_store::{
    EmailContactPreferences, EmailContactPurpose, EmailContactRecord, EmailMessageKind,
    EmailVerificationPolicy, NewEmailMessage, Store, StoreError, normalize_email_address,
    valid_email_token,
};
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{AuthCaller, AuthError, Caller, Role};
use crate::email::EmailRuntime;
use crate::email::catalog::{self, EmailContentError, EmailMessagesConfig, RenderValues};

/// Tenant contact-management scope.
pub const CONTACTS_MANAGE_SCOPE: &str = "contacts:manage";
/// Panel messaging scope.
pub const EMAIL_MESSAGES_SEND_SCOPE: &str = "messages:send";

/// A tenant email contact visible to its tenant.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct EmailContactInfo {
    /// Contact identifier.
    pub id: Uuid,
    /// `billing`, `security`, or `general`.
    pub purpose: String,
    /// Normalized address.
    pub address: String,
    /// Whether the address has been verified.
    pub verified: bool,
    /// Verification timestamp, when verified.
    #[schema(required = true)]
    pub verified_at: Option<String>,
    /// Creation timestamp.
    pub created_at: String,
    /// Last update timestamp.
    pub updated_at: String,
}

/// List of tenant email contacts.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct EmailContactList {
    /// Contacts in creation order.
    pub items: Vec<EmailContactInfo>,
}

/// Request to add an unverified tenant contact.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateEmailContactRequest {
    /// `billing`, `security`, or `general`.
    pub purpose: String,
    /// Email address to verify.
    pub address: String,
}

/// Optional message preferences for one tenant contact.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct ContactMessagePreferences {
    /// Contact identifier.
    pub contact_id: Uuid,
    /// Contact address.
    pub address: String,
    /// Receive optional budget alerts.
    pub budget_alert: bool,
    /// Receive optional credential-created notices.
    pub credential_created: bool,
    /// Receive optional credential-expiring notices.
    pub credential_expiring: bool,
}

/// Request to change optional preferences for one tenant contact.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateContactMessagePreferences {
    /// Receive optional budget alerts.
    #[serde(default)]
    pub budget_alert: Option<bool>,
    /// Receive optional credential-created notices.
    #[serde(default)]
    pub credential_created: Option<bool>,
    /// Receive optional credential-expiring notices.
    #[serde(default)]
    pub credential_expiring: Option<bool>,
}

/// Accepted verification resend or panel message.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct EmailAccepted {
    /// Always true for an accepted request.
    pub accepted: bool,
    /// Verification link lifetime in seconds, for verification resends.
    #[schema(required = true)]
    pub expires_in_seconds: Option<u64>,
}

/// Restricted panel message request. No free-text fields are accepted.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PanelEmailMessageRequest {
    /// Allowlisted message type.
    pub message_type: String,
    /// Recipient address.
    pub recipient: String,
    /// Optional opaque panel token appended to the configured link.
    #[serde(default)]
    pub token: Option<String>,
}

/// Request to consume an email verification token.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct EmailVerificationConfirmRequest {
    /// Opaque token from a verification link.
    pub token: String,
}

/// Confirmation that a verification token was consumed.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct EmailVerificationConfirmed {
    /// Always true after a successful confirmation.
    pub verified: bool,
    /// `contact` or `signup`.
    pub purpose: String,
    /// Owning tenant, when the token was tenant-scoped.
    #[schema(required = true)]
    pub tenant_id: Option<Uuid>,
    /// Verified contact, when the token targeted a contact.
    #[schema(required = true)]
    pub contact_id: Option<Uuid>,
    /// Sign-up state after completing a sign-up verification, when applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub signup_status: Option<String>,
    /// Show-once tenant credential issued after a verified sign-up.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub credential: Option<crate::signup::SignupCredential>,
}

/// Request to apply an unsubscribe token.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct EmailUnsubscribeRequest {
    /// Opaque token from an unsubscribe link.
    pub token: String,
}

/// Result of applying an unsubscribe token.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct EmailUnsubscribed {
    /// Always true for a well-formed request.
    pub unsubscribed: bool,
}

/// Internal email message operation error.
#[derive(Debug, thiserror::Error)]
pub enum EmailMessageError {
    /// Deployment configuration is incomplete or invalid.
    #[error("{0}")]
    Configuration(String),
    /// Request values are invalid.
    #[error("{0}")]
    Validation(String),
    /// Persistence failed.
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<EmailContentError> for EmailMessageError {
    fn from(error: EmailContentError) -> Self {
        match error {
            EmailContentError::Configuration(message) => Self::Configuration(message),
            EmailContentError::Validation(message) => Self::Validation(message),
        }
    }
}

impl From<sqlx::Error> for EmailMessageError {
    fn from(error: sqlx::Error) -> Self {
        Self::Store(StoreError::Database(error))
    }
}

impl From<EmailMessageError> for ApiError {
    fn from(error: EmailMessageError) -> Self {
        match error {
            EmailMessageError::Configuration(message) => Self::Unavailable(message),
            EmailMessageError::Validation(message) => Self::BadRequest(message),
            EmailMessageError::Store(error) => Self::from(error),
        }
    }
}

fn require_tenant_scope(caller: &Caller, scope: &str) -> Result<TenantId, ApiError> {
    // Tenant panel credentials are API keys for the tenant_admin role with no app
    // binding; app keys, OAuth client tokens, and delegated grants are rejected.
    if caller.oauth_client
        || caller.grant.is_some()
        || caller.app_id.is_some()
        || caller.role != Role::TenantAdmin
        || !caller.scopes.contains(scope)
    {
        return Err(AuthError::Forbidden.into());
    }
    caller.tenant_id.ok_or_else(|| AuthError::Forbidden.into())
}

fn email_runtime(state: &AppState) -> Result<&EmailRuntime, ApiError> {
    state
        .email
        .as_deref()
        .ok_or_else(|| ApiError::Unavailable("email is not configured".into()))
}

fn contact_info(record: EmailContactRecord) -> EmailContactInfo {
    EmailContactInfo {
        id: record.id,
        purpose: record.purpose.as_str().to_owned(),
        address: record.address,
        verified: record.verified_at.is_some(),
        verified_at: record.verified_at,
        created_at: record.created_at,
        updated_at: record.updated_at,
    }
}

fn verification_policy(config: &EmailMessagesConfig) -> EmailVerificationPolicy {
    EmailVerificationPolicy {
        ttl_seconds: i64::try_from(config.verification_ttl_seconds).unwrap_or(86_400),
        resend_interval_seconds: i64::try_from(config.verification_resend_seconds).unwrap_or(300),
        max_per_hour: i64::from(config.verification_resend_limit),
    }
}

#[allow(clippy::too_many_arguments)]
async fn build_message_core_tx(
    store: &Store,
    config: &EmailMessagesConfig,
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Option<TenantId>,
    kind: EmailMessageKind,
    recipient: &str,
    token: Option<&str>,
    threshold_percent: Option<u32>,
    threshold_amounts_usd: Option<&[String]>,
    idempotency_key: Option<String>,
) -> Result<NewEmailMessage, EmailMessageError> {
    let address_hash = store.email_address_hash(recipient)?;
    let action_url = catalog::action_link(config, kind, token)?;
    let unsubscribe_url = if kind.optional() {
        let raw = store
            .create_unsubscribe_token_tx(tx, tenant_id, &address_hash, kind)
            .await?;
        Some(catalog::unsubscribe_link(config, kind, &raw)?)
    } else {
        None
    };
    let rendered = catalog::render_email(
        config,
        kind,
        &RenderValues {
            action_url: Some(action_url),
            unsubscribe_url,
            threshold_percent,
            threshold_amounts_usd: threshold_amounts_usd.map(<[String]>::to_vec),
            expires_in: None,
        },
    )?;
    Ok(NewEmailMessage {
        idempotency_key: idempotency_key.unwrap_or_else(|| {
            format!(
                "email-message:{}:{}:{}",
                kind.as_str(),
                tenant_id.map_or_else(|| "deployment".to_owned(), |id| id.0.to_string()),
                Uuid::now_v7()
            )
        }),
        tenant_id,
        message_type: kind.as_str().to_owned(),
        priority: kind.priority(),
        recipient: recipient.to_owned(),
        subject: rendered.subject,
        text_body: rendered.text_body,
        html_body: Some(rendered.html_body),
        attachment_bytes: 0,
    })
}

#[allow(clippy::too_many_arguments)]
async fn build_message_tx(
    store: &Store,
    config: &EmailMessagesConfig,
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Option<TenantId>,
    kind: EmailMessageKind,
    recipient: &str,
    token: Option<&str>,
    threshold_percent: Option<u32>,
) -> Result<NewEmailMessage, EmailMessageError> {
    build_message_core_tx(
        store,
        config,
        tx,
        tenant_id,
        kind,
        recipient,
        token,
        threshold_percent,
        None,
        None,
    )
    .await
}

async fn enqueue_for_recipient(
    store: &Store,
    config: &EmailMessagesConfig,
    tenant_id: Option<TenantId>,
    kind: EmailMessageKind,
    recipient: &str,
    token: Option<&str>,
    threshold_percent: Option<u32>,
) -> Result<Option<Uuid>, EmailMessageError> {
    let normalized = normalize_email_address(recipient)
        .map_err(|error| EmailMessageError::Validation(error.to_string()))?;
    let address_hash = store.email_address_hash(&normalized)?;
    if kind != EmailMessageKind::VerifyEmail
        && let Some(tenant_id) = tenant_id
        && store
            .email_address_is_unverified_contact(tenant_id, &address_hash)
            .await?
    {
        return Ok(None);
    }
    if kind.optional()
        && !store
            .email_preference_enabled(tenant_id, &address_hash, kind)
            .await?
    {
        return Ok(None);
    }
    if store.is_email_suppressed(&normalized).await? {
        return Ok(None);
    }
    let mut tx = store.pool().begin().await?;
    let message = build_message_tx(
        store,
        config,
        &mut tx,
        tenant_id,
        kind,
        &normalized,
        token,
        threshold_percent,
    )
    .await?;
    let id = store.enqueue_email_tx(&mut tx, &message).await?;
    tx.commit().await.map_err(StoreError::Database)?;
    Ok(Some(id))
}

#[allow(clippy::too_many_arguments)]
async fn enqueue_verification_tx(
    store: &Store,
    config: &EmailMessagesConfig,
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Option<TenantId>,
    contact_id: Option<Uuid>,
    recipient: &str,
    address_hash: &str,
    purpose: &str,
    token: Option<&str>,
    enforce_resend: bool,
) -> Result<Option<Uuid>, EmailMessageError> {
    let policy = verification_policy(config);
    let raw_token = store
        .issue_email_verification_token_tx(
            tx,
            tenant_id,
            contact_id,
            purpose,
            address_hash,
            token,
            policy,
            enforce_resend,
        )
        .await?;
    let Some(raw_token) = raw_token else {
        return Ok(None);
    };
    let message = build_message_tx(
        store,
        config,
        tx,
        tenant_id,
        EmailMessageKind::VerifyEmail,
        recipient,
        Some(&raw_token),
        None,
    )
    .await?;
    let id = store.enqueue_email_tx(tx, &message).await?;
    Ok(Some(id))
}

/// Enqueues a sign-up verification email linked to a sign-up request in the caller transaction.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn enqueue_signup_verification_tx(
    store: &Store,
    config: &EmailMessagesConfig,
    tx: &mut Transaction<'_, Postgres>,
    signup_id: Uuid,
    recipient: &str,
    address_hash: &str,
    enforce_resend: bool,
) -> Result<Option<Uuid>, EmailMessageError> {
    let policy = verification_policy(config);
    let raw_token = store
        .issue_signup_verification_token_tx(tx, signup_id, address_hash, policy, enforce_resend)
        .await?;
    let Some(raw_token) = raw_token else {
        return Ok(None);
    };
    let message = build_message_tx(
        store,
        config,
        tx,
        None,
        EmailMessageKind::VerifyEmail,
        recipient,
        Some(&raw_token),
        None,
    )
    .await?;
    let id = store.enqueue_email_tx(tx, &message).await?;
    Ok(Some(id))
}

/// Enqueues an invitation email with a show-once token in the caller transaction.
pub(crate) async fn enqueue_tenant_invite_tx(
    store: &Store,
    config: &EmailMessagesConfig,
    tx: &mut Transaction<'_, Postgres>,
    recipient: &str,
    token: &str,
) -> Result<Option<Uuid>, EmailMessageError> {
    let normalized = normalize_email_address(recipient)
        .map_err(|error| EmailMessageError::Validation(error.to_string()))?;
    if store.is_email_suppressed(&normalized).await? {
        return Ok(None);
    }
    let message = build_message_tx(
        store,
        config,
        tx,
        None,
        EmailMessageKind::TenantInvite,
        &normalized,
        Some(token),
        None,
    )
    .await?;
    let id = store.enqueue_email_tx(tx, &message).await?;
    Ok(Some(id))
}

/// Sends one direct fixed message, returning `None` when policy skips delivery.
pub async fn send_direct_message(
    store: &Store,
    config: &EmailMessagesConfig,
    tenant_id: Option<TenantId>,
    kind: EmailMessageKind,
    recipient: &str,
    token: Option<&str>,
    threshold_percent: Option<u32>,
) -> Result<Option<Uuid>, EmailMessageError> {
    enqueue_for_recipient(
        store,
        config,
        tenant_id,
        kind,
        recipient,
        token,
        threshold_percent,
    )
    .await
}

/// Sends a fixed message to every verified contact of the message's purpose.
pub async fn notify_tenant_contacts(
    store: &Store,
    config: &EmailMessagesConfig,
    tenant_id: TenantId,
    kind: EmailMessageKind,
    threshold_percent: Option<u32>,
) -> Result<Vec<Uuid>, EmailMessageError> {
    let purpose = kind.contact_purpose().ok_or_else(|| {
        EmailMessageError::Validation("message type does not target tenant contacts".into())
    })?;
    let contacts = store
        .list_verified_email_contacts_for_purpose(tenant_id, purpose)
        .await?;
    let mut sent = Vec::new();
    for contact in contacts {
        if let Some(id) = send_direct_message(
            store,
            config,
            Some(tenant_id),
            kind,
            &contact.address,
            None,
            threshold_percent,
        )
        .await?
        {
            sent.push(id);
        }
    }
    Ok(sent)
}

/// Sends an optional admin alert to configured admin addresses.
pub async fn notify_admins(
    store: &Store,
    config: &EmailMessagesConfig,
    kind: EmailMessageKind,
) -> Result<Vec<Uuid>, EmailMessageError> {
    if !kind.admin_message() {
        return Err(EmailMessageError::Validation(
            "message type does not target admins".into(),
        ));
    }
    let mut sent = Vec::new();
    for address in &config.admin_addresses {
        if let Some(id) =
            send_direct_message(store, config, None, kind, address, None, None).await?
        {
            sent.push(id);
        }
    }
    Ok(sent)
}

/// Seam for tenant invitations sent by a panel or sign-up flow.
pub async fn send_tenant_invite(
    store: &Store,
    config: &EmailMessagesConfig,
    tenant_id: TenantId,
    recipient: &str,
    token: Option<&str>,
) -> Result<Option<Uuid>, EmailMessageError> {
    send_direct_message(
        store,
        config,
        Some(tenant_id),
        EmailMessageKind::TenantInvite,
        recipient,
        token,
        None,
    )
    .await
}

/// Seam for team invitations sent by the tenant panel.
pub async fn send_team_invite(
    store: &Store,
    config: &EmailMessagesConfig,
    tenant_id: TenantId,
    recipient: &str,
    token: Option<&str>,
) -> Result<Option<Uuid>, EmailMessageError> {
    send_direct_message(
        store,
        config,
        Some(tenant_id),
        EmailMessageKind::TeamInvite,
        recipient,
        token,
        None,
    )
    .await
}

/// Seam for an approved sign-up sent by the sign-up flow.
pub async fn send_signup_approved(
    store: &Store,
    config: &EmailMessagesConfig,
    tenant_id: Option<TenantId>,
    recipient: &str,
    token: Option<&str>,
) -> Result<Option<Uuid>, EmailMessageError> {
    send_direct_message(
        store,
        config,
        tenant_id,
        EmailMessageKind::SignupApproved,
        recipient,
        token,
        None,
    )
    .await
}

/// Seam for a rejected sign-up sent by the sign-up flow.
pub async fn send_signup_rejected(
    store: &Store,
    config: &EmailMessagesConfig,
    tenant_id: Option<TenantId>,
    recipient: &str,
    token: Option<&str>,
) -> Result<Option<Uuid>, EmailMessageError> {
    send_direct_message(
        store,
        config,
        tenant_id,
        EmailMessageKind::SignupRejected,
        recipient,
        token,
        None,
    )
    .await
}

/// Enqueues coalesced budget alert and limit-reached messages in an existing transaction.
///
/// Deterministic outbox idempotency keys make repeated calls for the same evaluation
/// batch safe; verified billing contacts are filtered by suppression and optional
/// `budget_alert` preference (the limit-reached notice is mandatory).
#[allow(clippy::too_many_arguments)]
pub async fn enqueue_budget_alert_messages_tx(
    store: &Store,
    config: &EmailMessagesConfig,
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: TenantId,
    batch_id: Uuid,
    threshold_amounts_usd: &[String],
    limit_reached: bool,
) -> Result<Vec<Uuid>, EmailMessageError> {
    let contacts = store
        .list_verified_email_contacts_for_purpose_tx(tx, tenant_id, EmailContactPurpose::Billing)
        .await?;
    let mut queued = Vec::new();
    for contact in contacts {
        if store
            .email_hash_is_suppressed_tx(tx, &contact.address_hash)
            .await?
        {
            continue;
        }
        if !threshold_amounts_usd.is_empty()
            && store
                .email_preference_enabled_tx(
                    tx,
                    Some(tenant_id),
                    &contact.address_hash,
                    EmailMessageKind::BudgetAlert,
                )
                .await?
        {
            let message = build_message_core_tx(
                store,
                config,
                tx,
                Some(tenant_id),
                EmailMessageKind::BudgetAlert,
                &contact.address,
                None,
                None,
                Some(threshold_amounts_usd),
                Some(format!("budget-alert:{batch_id}:{}", contact.address_hash)),
            )
            .await?;
            queued.push(store.enqueue_email_tx(tx, &message).await?);
        }
        if limit_reached {
            let message = build_message_core_tx(
                store,
                config,
                tx,
                Some(tenant_id),
                EmailMessageKind::SpendLimitReached,
                &contact.address,
                None,
                None,
                None,
                Some(format!(
                    "spend-limit-reached:{batch_id}:{}",
                    contact.address_hash
                )),
            )
            .await?;
            queued.push(store.enqueue_email_tx(tx, &message).await?);
        }
    }
    Ok(queued)
}

/// Seam for a budget alert sent by the budget-alert slice.
pub async fn send_budget_alert(
    store: &Store,
    config: &EmailMessagesConfig,
    tenant_id: TenantId,
    threshold_percent: u32,
) -> Result<Vec<Uuid>, EmailMessageError> {
    notify_tenant_contacts(
        store,
        config,
        tenant_id,
        EmailMessageKind::BudgetAlert,
        Some(threshold_percent),
    )
    .await
}

/// Seam for a spend-limit-reached notice sent by the spend-limit slice.
pub async fn send_spend_limit_reached(
    store: &Store,
    config: &EmailMessagesConfig,
    tenant_id: TenantId,
) -> Result<Vec<Uuid>, EmailMessageError> {
    notify_tenant_contacts(
        store,
        config,
        tenant_id,
        EmailMessageKind::SpendLimitReached,
        None,
    )
    .await
}

/// Seam for tenant suspension notices.
pub async fn send_tenant_suspended(
    store: &Store,
    config: &EmailMessagesConfig,
    tenant_id: TenantId,
) -> Result<Vec<Uuid>, EmailMessageError> {
    notify_tenant_contacts(
        store,
        config,
        tenant_id,
        EmailMessageKind::TenantSuspended,
        None,
    )
    .await
}

/// Seam for tenant deletion notices.
pub async fn send_tenant_deleting(
    store: &Store,
    config: &EmailMessagesConfig,
    tenant_id: TenantId,
) -> Result<Vec<Uuid>, EmailMessageError> {
    notify_tenant_contacts(
        store,
        config,
        tenant_id,
        EmailMessageKind::TenantDeleting,
        None,
    )
    .await
}

/// Seam for credential-created security notices.
pub async fn send_credential_created(
    store: &Store,
    config: &EmailMessagesConfig,
    tenant_id: TenantId,
) -> Result<Vec<Uuid>, EmailMessageError> {
    notify_tenant_contacts(
        store,
        config,
        tenant_id,
        EmailMessageKind::CredentialCreated,
        None,
    )
    .await
}

/// Seam for credential-expiring security notices.
pub async fn send_credential_expiring(
    store: &Store,
    config: &EmailMessagesConfig,
    tenant_id: TenantId,
) -> Result<Vec<Uuid>, EmailMessageError> {
    notify_tenant_contacts(
        store,
        config,
        tenant_id,
        EmailMessageKind::CredentialExpiring,
        None,
    )
    .await
}

/// Seam for a waiting sign-up admin alert.
pub async fn send_admin_signup_waiting(
    store: &Store,
    config: &EmailMessagesConfig,
) -> Result<Vec<Uuid>, EmailMessageError> {
    notify_admins(store, config, EmailMessageKind::AdminSignupWaiting).await
}

/// Seam for an email-delivery-failing admin alert.
pub async fn send_admin_email_failing(
    store: &Store,
    config: &EmailMessagesConfig,
) -> Result<Vec<Uuid>, EmailMessageError> {
    notify_admins(store, config, EmailMessageKind::AdminEmailFailing).await
}

/// Seam for sign-up verification emails; issues and stores a hashed token.
pub async fn send_verify_email(
    store: &Store,
    config: &EmailMessagesConfig,
    tenant_id: Option<TenantId>,
    recipient: &str,
) -> Result<Option<Uuid>, EmailMessageError> {
    let normalized = normalize_email_address(recipient)
        .map_err(|error| EmailMessageError::Validation(error.to_string()))?;
    let address_hash = store.email_address_hash(&normalized)?;
    if store.is_email_suppressed(&normalized).await? {
        return Ok(None);
    }
    let mut tx = store.pool().begin().await?;
    let id = enqueue_verification_tx(
        store,
        config,
        &mut tx,
        tenant_id,
        None,
        &normalized,
        &address_hash,
        "signup",
        None,
        false,
    )
    .await?;
    tx.commit().await.map_err(StoreError::Database)?;
    Ok(id)
}

/// Lists tenant contacts.
#[utoipa::path(
    get,
    path = "/v1/contacts",
    operation_id = "listEmailContacts",
    tag = "email",
    summary = "List tenant email contacts",
    responses((status = 200, description = "Successful response", body = EmailContactList))
)]
pub(crate) async fn list_contacts(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
) -> Result<Json<EmailContactList>, ApiError> {
    let tenant_id = require_tenant_scope(&caller, CONTACTS_MANAGE_SCOPE)?;
    let contacts = state.store.list_email_contacts(tenant_id).await?;
    Ok(Json(EmailContactList {
        items: contacts.into_iter().map(contact_info).collect(),
    }))
}

/// Adds an unverified tenant contact and sends its verification link.
#[utoipa::path(
    post,
    path = "/v1/contacts",
    operation_id = "createEmailContact",
    tag = "email",
    summary = "Add a tenant email contact",
    request_body = CreateEmailContactRequest,
    responses((status = 201, description = "Successful response", body = EmailContactInfo))
)]
pub(crate) async fn create_contact(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Json(request): Json<CreateEmailContactRequest>,
) -> Result<Response, ApiError> {
    let tenant_id = require_tenant_scope(&caller, CONTACTS_MANAGE_SCOPE)?;
    let runtime = email_runtime(&state)?;
    let config = &runtime.config.messages;
    let purpose = EmailContactPurpose::parse(&request.purpose)
        .ok_or_else(|| ApiError::BadRequest("invalid contact purpose".into()))?;
    let normalized = normalize_email_address(&request.address)
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let address_hash = state.store.email_address_hash(&normalized)?;
    let mut tx = state
        .store
        .pool()
        .begin()
        .await
        .map_err(StoreError::Database)?;
    if !state
        .store
        .consume_email_address_rate_limit_tx(
            &mut tx,
            &address_hash,
            i64::from(config.address_hourly_limit),
        )
        .await?
    {
        tx.rollback().await.map_err(StoreError::Database)?;
        return Err(ApiError::RateLimited);
    }
    let record = state
        .store
        .create_email_contact_tx(&mut tx, tenant_id, purpose, &normalized)
        .await?;
    let id = enqueue_verification_tx(
        &state.store,
        config,
        &mut tx,
        Some(tenant_id),
        Some(record.id),
        &record.address,
        &record.address_hash,
        "contact",
        None,
        false,
    )
    .await?
    .ok_or_else(|| ApiError::Internal("verification token was not issued".into()))?;
    let _ = id;
    tx.commit().await.map_err(StoreError::Database)?;
    Ok((StatusCode::CREATED, Json(contact_info(record))).into_response())
}

/// Deletes a tenant contact.
#[utoipa::path(
    delete,
    path = "/v1/contacts/{contact_id}",
    operation_id = "deleteEmailContact",
    tag = "email",
    summary = "Delete a tenant email contact",
    params(("contact_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = crate::wire::DeletedResource))
)]
pub(crate) async fn delete_contact(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(contact_id): Path<Uuid>,
) -> Result<Json<crate::wire::DeletedResource>, ApiError> {
    let tenant_id = require_tenant_scope(&caller, CONTACTS_MANAGE_SCOPE)?;
    if !state
        .store
        .delete_email_contact(tenant_id, contact_id)
        .await?
    {
        return Err(ApiError::NotFound("contact not found".into()));
    }
    Ok(Json(crate::wire::DeletedResource { deleted: true }))
}

/// Resends a contact verification link within resend and address limits.
#[utoipa::path(
    post,
    path = "/v1/contacts/{contact_id}/verify",
    operation_id = "resendContactVerification",
    tag = "email",
    summary = "Resend a contact verification link",
    params(("contact_id" = Uuid, Path)),
    responses((status = 202, description = "Successful response", body = EmailAccepted))
)]
pub(crate) async fn resend_contact_verification(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(contact_id): Path<Uuid>,
) -> Result<(StatusCode, Json<EmailAccepted>), ApiError> {
    let tenant_id = require_tenant_scope(&caller, CONTACTS_MANAGE_SCOPE)?;
    let runtime = email_runtime(&state)?;
    let config = &runtime.config.messages;
    let contact = state
        .store
        .get_email_contact(tenant_id, contact_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("contact not found".into()))?;
    let accepted = EmailAccepted {
        accepted: true,
        expires_in_seconds: Some(config.verification_ttl_seconds),
    };
    if contact.verified_at.is_some() {
        return Ok((StatusCode::ACCEPTED, Json(accepted)));
    }
    let mut tx = state
        .store
        .pool()
        .begin()
        .await
        .map_err(StoreError::Database)?;
    if !state
        .store
        .consume_email_address_rate_limit_tx(
            &mut tx,
            &contact.address_hash,
            i64::from(config.address_hourly_limit),
        )
        .await?
    {
        tx.rollback().await.map_err(StoreError::Database)?;
        return Err(ApiError::RateLimited);
    }
    let sent = enqueue_verification_tx(
        &state.store,
        config,
        &mut tx,
        Some(tenant_id),
        Some(contact.id),
        &contact.address,
        &contact.address_hash,
        "contact",
        None,
        true,
    )
    .await?;
    if sent.is_none() {
        tx.rollback().await.map_err(StoreError::Database)?;
        return Err(ApiError::RateLimited);
    }
    tx.commit().await.map_err(StoreError::Database)?;
    Ok((StatusCode::ACCEPTED, Json(accepted)))
}

/// Returns optional message preferences for one tenant contact.
#[utoipa::path(
    get,
    path = "/v1/contacts/{contact_id}/preferences",
    operation_id = "getContactPreferences",
    tag = "email",
    summary = "Get tenant contact message preferences",
    params(("contact_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = ContactMessagePreferences))
)]
pub(crate) async fn get_contact_preferences(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(contact_id): Path<Uuid>,
) -> Result<Json<ContactMessagePreferences>, ApiError> {
    let tenant_id = require_tenant_scope(&caller, CONTACTS_MANAGE_SCOPE)?;
    let contact = state
        .store
        .get_email_contact(tenant_id, contact_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("contact not found".into()))?;
    let preferences = state
        .store
        .contact_email_preferences(tenant_id, contact_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("contact not found".into()))?;
    Ok(Json(preferences_response(contact, preferences)))
}

/// Updates optional message preferences for one tenant contact.
#[utoipa::path(
    put,
    path = "/v1/contacts/{contact_id}/preferences",
    operation_id = "updateContactPreferences",
    tag = "email",
    summary = "Update tenant contact message preferences",
    params(("contact_id" = Uuid, Path)),
    request_body = UpdateContactMessagePreferences,
    responses((status = 200, description = "Successful response", body = ContactMessagePreferences))
)]
pub(crate) async fn update_contact_preferences(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(contact_id): Path<Uuid>,
    Json(request): Json<UpdateContactMessagePreferences>,
) -> Result<Json<ContactMessagePreferences>, ApiError> {
    let tenant_id = require_tenant_scope(&caller, CONTACTS_MANAGE_SCOPE)?;
    let contact = state
        .store
        .get_email_contact(tenant_id, contact_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("contact not found".into()))?;
    for (kind, enabled) in [
        (EmailMessageKind::BudgetAlert, request.budget_alert),
        (
            EmailMessageKind::CredentialCreated,
            request.credential_created,
        ),
        (
            EmailMessageKind::CredentialExpiring,
            request.credential_expiring,
        ),
    ] {
        if let Some(enabled) = enabled {
            let found = state
                .store
                .set_contact_email_preference(tenant_id, contact_id, kind, enabled)
                .await?;
            if !found {
                return Err(ApiError::NotFound("contact not found".into()));
            }
        }
    }
    let preferences = state
        .store
        .contact_email_preferences(tenant_id, contact_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("contact not found".into()))?;
    Ok(Json(preferences_response(contact, preferences)))
}

fn preferences_response(
    contact: EmailContactRecord,
    preferences: EmailContactPreferences,
) -> ContactMessagePreferences {
    ContactMessagePreferences {
        contact_id: contact.id,
        address: contact.address,
        budget_alert: preferences.budget_alert,
        credential_created: preferences.credential_created,
        credential_expiring: preferences.credential_expiring,
    }
}

/// Restricted panel messaging endpoint: allowlisted fixed messages only.
#[utoipa::path(
    post,
    path = "/v1/email/messages",
    operation_id = "sendPanelEmailMessage",
    tag = "email",
    summary = "Send an allowlisted panel email message",
    request_body = PanelEmailMessageRequest,
    responses((status = 202, description = "Successful response", body = EmailAccepted))
)]
pub(crate) async fn send_panel_message(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Json(request): Json<PanelEmailMessageRequest>,
) -> Result<(StatusCode, Json<EmailAccepted>), ApiError> {
    let tenant_id = require_tenant_scope(&caller, EMAIL_MESSAGES_SEND_SCOPE)?;
    let runtime = email_runtime(&state)?;
    let config = &runtime.config.messages;
    let kind = EmailMessageKind::parse(request.message_type.trim())
        .filter(|kind| kind.panel_allowed())
        .ok_or_else(|| {
            ApiError::BadRequest("message type is not allowed on the panel endpoint".into())
        })?;
    if let Some(token) = &request.token
        && !valid_email_token(token)
    {
        return Err(ApiError::BadRequest("invalid message token".into()));
    }
    let normalized = normalize_email_address(&request.recipient)
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let address_hash = state.store.email_address_hash(&normalized)?;
    let accepted = EmailAccepted {
        accepted: true,
        expires_in_seconds: None,
    };
    // Suppressed addresses are accepted without queueing so callers cannot probe.
    if state.store.is_email_suppressed(&normalized).await? {
        return Ok((StatusCode::ACCEPTED, Json(accepted)));
    }
    let mut tx = state
        .store
        .pool()
        .begin()
        .await
        .map_err(StoreError::Database)?;
    let tenant_ok = state
        .store
        .consume_email_tenant_rate_limit_tx(
            &mut tx,
            tenant_id,
            i64::from(config.tenant_hourly_limit),
        )
        .await?;
    let address_ok = if tenant_ok {
        state
            .store
            .consume_email_address_rate_limit_tx(
                &mut tx,
                &address_hash,
                i64::from(config.address_hourly_limit),
            )
            .await?
    } else {
        false
    };
    if !tenant_ok || !address_ok {
        tx.rollback().await.map_err(StoreError::Database)?;
        return Err(ApiError::RateLimited);
    }
    let unverified = state
        .store
        .email_address_is_unverified_contact(tenant_id, &address_hash)
        .await?;
    if unverified && kind != EmailMessageKind::VerifyEmail {
        tx.commit().await.map_err(StoreError::Database)?;
        return Ok((StatusCode::ACCEPTED, Json(accepted)));
    }
    match kind {
        EmailMessageKind::VerifyEmail => {
            let contact_id = if unverified {
                state
                    .store
                    .unverified_contact_id(tenant_id, &address_hash)
                    .await?
            } else {
                None
            };
            let purpose = if contact_id.is_some() {
                "contact"
            } else {
                "signup"
            };
            let sent = enqueue_verification_tx(
                &state.store,
                config,
                &mut tx,
                Some(tenant_id),
                contact_id,
                &normalized,
                &address_hash,
                purpose,
                request.token.as_deref(),
                false,
            )
            .await?;
            if sent.is_none() {
                tx.rollback().await.map_err(StoreError::Database)?;
                return Err(ApiError::RateLimited);
            }
        }
        _ => {
            let message = build_message_tx(
                &state.store,
                config,
                &mut tx,
                Some(tenant_id),
                kind,
                &normalized,
                request.token.as_deref(),
                None,
            )
            .await?;
            match state.store.enqueue_email_tx(&mut tx, &message).await {
                Ok(_) => {}
                Err(StoreError::Conflict(_)) => {
                    tx.commit().await.map_err(StoreError::Database)?;
                    return Ok((StatusCode::ACCEPTED, Json(accepted)));
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
    tx.commit().await.map_err(StoreError::Database)?;
    Ok((StatusCode::ACCEPTED, Json(accepted)))
}

/// Consumes a single-use verification token.
#[utoipa::path(
    post,
    path = "/v1/email/verifications/confirm",
    operation_id = "confirmEmailVerification",
    tag = "email",
    summary = "Verify an email address with a single-use token",
    request_body = EmailVerificationConfirmRequest,
    responses((status = 200, description = "Successful response", body = EmailVerificationConfirmed))
)]
pub(crate) async fn confirm_email_verification(
    State(state): State<AppState>,
    Json(request): Json<EmailVerificationConfirmRequest>,
) -> Result<Json<EmailVerificationConfirmed>, ApiError> {
    if !valid_email_token(&request.token) {
        return Err(ApiError::BadRequest(
            "invalid or expired verification link".into(),
        ));
    }
    let result = state
        .store
        .confirm_email_verification(&request.token)
        .await?
        .ok_or_else(|| ApiError::BadRequest("invalid or expired verification link".into()))?;
    if let Some(signup_id) = result.signup_id {
        let (outcome, credential) =
            crate::signup::complete_signup_verification(&state, signup_id).await?;
        return Ok(Json(EmailVerificationConfirmed {
            verified: true,
            purpose: result.purpose,
            tenant_id: outcome.tenant_id,
            contact_id: result.contact_id,
            signup_status: Some(outcome.status),
            credential,
        }));
    }
    Ok(Json(EmailVerificationConfirmed {
        verified: true,
        purpose: result.purpose,
        tenant_id: result.tenant_id.map(|id| id.0),
        contact_id: result.contact_id,
        signup_status: None,
        credential: None,
    }))
}

/// Applies an unsubscribe token to its optional message preference.
#[utoipa::path(
    post,
    path = "/v1/email/unsubscribe",
    operation_id = "unsubscribeEmail",
    tag = "email",
    summary = "Unsubscribe from an optional email message",
    request_body = EmailUnsubscribeRequest,
    responses((status = 200, description = "Successful response", body = EmailUnsubscribed))
)]
pub(crate) async fn unsubscribe_email(
    State(state): State<AppState>,
    Json(request): Json<EmailUnsubscribeRequest>,
) -> Result<Json<EmailUnsubscribed>, ApiError> {
    if !valid_email_token(&request.token) {
        return Err(ApiError::BadRequest("invalid unsubscribe token".into()));
    }
    let _ = state.store.apply_email_unsubscribe(&request.token).await?;
    Ok(Json(EmailUnsubscribed { unsubscribed: true }))
}
