//! Credential verification and operation authorization.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sap_domain::ResourceKind;

use axum::Json;
use axum::extract::{FromRequestParts, OptionalFromRequestParts};
use axum::http::header::WWW_AUTHENTICATE;
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use sap_domain::{ApiKeyId, AppId, PrincipalId, ResourceOwner, TenantId, TenantState};
use sap_store::Store;
use sha2::{Digest, Sha256};

/// Fixed tenant used by explicit loopback development mode.
pub const LOCAL_TENANT_ID: TenantId = TenantId(uuid::Uuid::from_u128(1));
/// Fixed app used by explicit loopback development mode.
pub const LOCAL_APP_ID: AppId = AppId(uuid::Uuid::from_u128(2));
/// Fixed principal used by explicit loopback development mode.
pub const LOCAL_PRINCIPAL_ID: PrincipalId = PrincipalId(uuid::Uuid::from_u128(3));
/// Fixed ownership used by explicit loopback development mode.
pub const LOCAL_OWNER: ResourceOwner = ResourceOwner {
    tenant_id: LOCAL_TENANT_ID,
    app_id: LOCAL_APP_ID,
};

/// Operations checked independently from route parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Read available model metadata.
    ModelsRead,
    /// Upload audio.
    AudioWrite,
    /// Create a processing job.
    JobsCreate,
    /// Read jobs, recordings, and transcripts.
    JobsRead,
    /// Read a closed transcript.
    TranscriptRead,
    /// Use live sessions.
    LiveUse,
    /// Manage speaker samples.
    SnippetsWrite,
    /// Read speaker samples.
    SnippetsRead,
    /// Request speech synthesis.
    TtsUse,
    /// Use conversations.
    ConversationUse,
    /// Read conversations.
    ConversationRead,
    /// Revoke delegated resource grants.
    GrantsManage,
    /// Manage webhook destinations and deliveries.
    WebhooksManage,
    /// Loosen a session's compliance level above the deployment default.
    ComplianceOverride,
    /// Manage app-scoped privacy export and deletion.
    PrivacyManage,
    /// Manage platform configuration.
    Admin,
    /// Read cluster capacity metrics.
    MetricsRead,
    /// Manage a tenant's apps and app API keys.
    AppsManage,
    /// Manage a tenant's OAuth clients.
    ClientsManage,
    /// Read a tenant's limits, usage, and management history.
    UsageRead,
    /// Change app and user limits within the tenant bound.
    LimitsManage,
}

impl Action {
    fn scope(self) -> Option<&'static str> {
        match self {
            Self::ModelsRead | Self::Admin => None,
            Self::GrantsManage => Some("grants:manage"),
            Self::ComplianceOverride => Some("compliance:override"),
            Self::AudioWrite => Some("audio:write"),
            Self::JobsCreate => Some("audio:write"),
            Self::JobsRead | Self::TranscriptRead => Some("jobs:read"),
            Self::LiveUse => Some("live:use"),
            Self::SnippetsWrite | Self::SnippetsRead => Some("snippets:write"),
            Self::TtsUse => Some("tts:use"),
            Self::ConversationUse | Self::ConversationRead => Some("conversation:use"),
            Self::WebhooksManage => Some("webhooks:manage"),
            Self::MetricsRead => Some("metrics:read"),
            Self::AppsManage => Some("apps:manage"),
            Self::ClientsManage => Some("clients:manage"),
            Self::UsageRead => Some("usage:read"),
            Self::LimitsManage => Some("limits:manage"),
            Self::PrivacyManage => Some("privacy:manage"),
        }
    }

    fn tenant_allowed(self) -> bool {
        matches!(
            self,
            Self::AppsManage | Self::ClientsManage | Self::UsageRead | Self::LimitsManage
        )
    }

    fn viewer_allowed(self) -> bool {
        matches!(
            self,
            Self::ModelsRead | Self::JobsRead | Self::TranscriptRead | Self::ConversationRead
        )
    }
}

/// Administrative access checked against an admin credential's scopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminAccess {
    /// Read tenant, app, key, and quota resources.
    TenantsRead,
    /// Mutate tenant, app, key, and quota resources.
    TenantsWrite,
    /// Read destination, speaker source, identity, and worker key settings.
    SettingsRead,
    /// Mutate destination, speaker source, identity, and worker key settings.
    SettingsWrite,
    /// Destructive settings changes: loosening compliance or shortening audit retention.
    SettingsDangerous,
    /// Read admin and model audit records across tenants.
    AuditRead,
    /// Read admin usage, cost, overhead and performance reports.
    BillingRead,
    /// Manage admin credentials (full access only).
    Credentials,
}

/// Coarse role attached to a credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Full platform administrator.
    Sysadmin,
    /// Tenant-level administrator for one tenant, without app ownership.
    TenantAdmin,
    /// App operations constrained by scopes.
    Member,
    /// Read-only app access.
    Viewer,
}

impl Role {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "sysadmin" => Some(Self::Sysadmin),
            "tenant_admin" => Some(Self::TenantAdmin),
            "member" => Some(Self::Member),
            "viewer" => Some(Self::Viewer),
            _ => None,
        }
    }

    /// Returns the stored role name.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Sysadmin => "sysadmin",
            Self::TenantAdmin => "tenant_admin",
            Self::Member => "member",
            Self::Viewer => "viewer",
        }
    }
}

/// HTTP header carrying an optional app-local end user reference for app keys.
///
/// The value is scoped to the app, ignored for delegated grants, and never logged.
pub const USER_REFERENCE_HEADER: &str = "Sap-User-Reference";

/// A delegated credential bound to one resource.
#[derive(Debug, Clone)]
pub struct GrantBinding {
    /// Grant identifier.
    pub id: uuid::Uuid,
    /// Bound resource kind.
    pub resource_kind: ResourceKind,
    /// Bound resource id.
    pub resource_id: uuid::Uuid,
    /// App-local user reference.
    pub user_ref: String,
    /// Remaining lifetime at authentication.
    pub expires_in: Duration,
}

/// A short-lived browser capability bound to one resource and operation.
#[derive(Debug, Clone)]
pub struct CapabilityBinding {
    /// Bound resource kind.
    pub resource_kind: ResourceKind,
    /// Bound resource id.
    pub resource_id: uuid::Uuid,
    /// Exact operation the capability authorizes.
    pub operation: String,
    /// App-local user reference bound when the capability was minted.
    pub user_ref: Option<String>,
}

/// Verified caller attached to a request.
#[derive(Debug, Clone)]
pub struct Caller {
    /// Principal that owns the credential.
    pub principal_id: PrincipalId,
    /// Owning tenant for app callers.
    pub tenant_id: Option<TenantId>,
    /// Owning app for app callers.
    pub app_id: Option<AppId>,
    /// Credential role.
    pub role: Role,
    /// Granted fine-grained scopes.
    pub scopes: HashSet<String>,
    /// Present when the caller is a delegated resource grant.
    pub grant: Option<GrantBinding>,
    /// Present when the caller authenticated with a recording capability or ticket.
    pub capability: Option<CapabilityBinding>,
    /// API key credential used to authenticate, when applicable.
    pub credential_id: Option<ApiKeyId>,
    /// Person identifier reported by the trusted admin panel; never used for authorization.
    pub reported_actor: Option<String>,
    /// Explicit app-local user reference supplied by an app-key request or ticket.
    pub user_reference: Option<String>,
    /// True for OAuth client-credentials tokens, which can never use admin routes.
    pub oauth_client: bool,
}

impl Caller {
    /// Returns the app ownership scope, rejecting global principals.
    pub fn owner(&self) -> Result<ResourceOwner, AuthError> {
        match (self.tenant_id, self.app_id) {
            (Some(tenant_id), Some(app_id)) => Ok(ResourceOwner { tenant_id, app_id }),
            _ => Err(AuthError::Forbidden),
        }
    }

    /// Returns the delegated resource binding, when present.
    pub fn grant(&self) -> Option<&GrantBinding> {
        self.grant.as_ref()
    }

    /// Returns the effective app-local user reference.
    ///
    /// Grants keep their own binding; app credentials use the explicit request input.
    #[must_use]
    pub fn user_ref(&self) -> Option<&str> {
        self.capability
            .as_ref()
            .and_then(|capability| capability.user_ref.as_deref())
            .or_else(|| self.grant.as_ref().map(|grant| grant.user_ref.as_str()))
            .or(self.user_reference.as_deref())
    }

    /// Resolves the tenant/app reporting scope for usage and cost routes.
    ///
    /// App credentials require `metrics:read` and are bounded to their own app.
    /// Tenant admin credentials require `usage:read` (or `metrics:read`) and see
    /// every app in their tenant. Delegated grants and admin credentials cannot
    /// read tenant reporting.
    pub fn reporting_scope(&self) -> Result<(TenantId, Option<AppId>), AuthError> {
        if self.grant.is_some() || self.capability.is_some() {
            return Err(AuthError::Forbidden);
        }
        match self.role {
            Role::TenantAdmin => {
                if self.app_id.is_some() {
                    return Err(AuthError::Forbidden);
                }
                let tenant_id = self.tenant_id.ok_or(AuthError::Forbidden)?;
                if self.scopes.contains("usage:read") || self.scopes.contains("metrics:read") {
                    Ok((tenant_id, None))
                } else {
                    Err(AuthError::Forbidden)
                }
            }
            Role::Member => {
                let owner = self.owner()?;
                if self.scopes.contains("metrics:read") {
                    Ok((owner.tenant_id, Some(owner.app_id)))
                } else {
                    Err(AuthError::Forbidden)
                }
            }
            Role::Sysadmin | Role::Viewer => Err(AuthError::Forbidden),
        }
    }

    /// Checks an operation that may only be performed with an app credential.
    pub fn require(&self, action: Action) -> Result<(), AuthError> {
        if self.grant.is_some() || self.capability.is_some() {
            return Err(AuthError::Forbidden);
        }
        self.check_permission(action)
    }

    /// Checks an operation that allows any valid delegated grant with permission.
    pub fn require_delegated(&self, action: Action) -> Result<(), AuthError> {
        self.check_permission(action)
    }

    /// Checks an admin operation against the credential's scoped admin access.
    pub fn require_admin(&self, access: AdminAccess) -> Result<(), AuthError> {
        if self.grant.is_some() || self.role != Role::Sysadmin {
            return Err(AuthError::Forbidden);
        }
        // Existing sysadmin credentials created before scoped admin access have no scopes
        // and retain full access.
        if self.scopes.is_empty() || self.scopes.contains("full") {
            return Ok(());
        }
        let allowed = match access {
            AdminAccess::TenantsRead => {
                self.scopes.contains("read_only") || self.scopes.contains("tenants")
            }
            AdminAccess::TenantsWrite => self.scopes.contains("tenants"),
            AdminAccess::SettingsRead => {
                self.scopes.contains("read_only") || self.scopes.contains("settings")
            }
            AdminAccess::SettingsWrite => self.scopes.contains("settings"),
            AdminAccess::SettingsDangerous => false,
            AdminAccess::AuditRead | AdminAccess::BillingRead => {
                self.scopes.contains("read_only") || self.scopes.contains("billing")
            }
            AdminAccess::Credentials => false,
        };
        if allowed {
            Ok(())
        } else {
            Err(AuthError::Forbidden)
        }
    }

    /// Checks a tenant-level operation requiring one tenant scope.
    pub fn require_tenant_scope(&self, scope: &str) -> Result<(), AuthError> {
        self.require_tenant_any(&[scope])
    }

    /// Checks a tenant-level operation requiring at least one listed scope.
    pub fn require_tenant_any(&self, scopes: &[&str]) -> Result<(), AuthError> {
        if self.grant.is_some()
            || self.role != Role::TenantAdmin
            || self.tenant_id.is_none()
            || self.app_id.is_some()
        {
            return Err(AuthError::Forbidden);
        }
        if scopes.iter().any(|scope| self.scopes.contains(*scope)) {
            Ok(())
        } else {
            Err(AuthError::Forbidden)
        }
    }

    /// Returns whether this caller has permission for `action` without producing an error.
    #[must_use]
    pub fn allows(&self, action: Action) -> bool {
        self.check_permission(action).is_ok()
    }

    /// Requires a tenant-admin credential with the action's scope and returns its tenant.
    pub fn require_tenant_admin(&self, action: Action) -> Result<TenantId, AuthError> {
        if self.oauth_client
            || self.role != Role::TenantAdmin
            || self.grant.is_some()
            || self.app_id.is_some()
        {
            return Err(AuthError::Forbidden);
        }
        let tenant_id = self.tenant_id.ok_or(AuthError::Forbidden)?;
        if !action.tenant_allowed() {
            return Err(AuthError::Forbidden);
        }
        self.check_permission(action)?;
        Ok(tenant_id)
    }

    /// Checks an operation against a resource, allowing a matching grant.
    pub fn require_resource(
        &self,
        action: Action,
        resource_kind: ResourceKind,
        resource_id: uuid::Uuid,
    ) -> Result<(), AuthError> {
        if let Some(grant) = &self.grant
            && (grant.resource_kind != resource_kind || grant.resource_id != resource_id)
        {
            return Err(AuthError::Forbidden);
        }
        if let Some(capability) = &self.capability
            && (capability.resource_kind != resource_kind || capability.resource_id != resource_id)
        {
            return Err(AuthError::Forbidden);
        }
        self.check_permission(action)
    }

    fn check_permission(&self, action: Action) -> Result<(), AuthError> {
        if self.oauth_client && action == Action::Admin {
            return Err(AuthError::Forbidden);
        }
        if self.role == Role::Sysadmin {
            return Ok(());
        }
        if action == Action::Admin {
            return Err(AuthError::Forbidden);
        }
        if action.tenant_allowed() {
            if self.role != Role::TenantAdmin
                || self.grant.is_some()
                || self.tenant_id.is_none()
                || self.app_id.is_some()
            {
                return Err(AuthError::Forbidden);
            }
            return match action.scope() {
                Some(scope) if self.scopes.contains(scope) => Ok(()),
                _ => Err(AuthError::Forbidden),
            };
        }
        if self.role == Role::TenantAdmin {
            return Err(AuthError::Forbidden);
        }
        if self.tenant_id.is_none() || self.app_id.is_none() {
            return Err(AuthError::Forbidden);
        }
        match self.role {
            Role::TenantAdmin => Err(AuthError::Forbidden),
            Role::Viewer if action.viewer_allowed() => Ok(()),
            Role::Viewer => Err(AuthError::Forbidden),
            Role::Member => match action.scope() {
                None => Ok(()),
                Some(scope) if self.scopes.contains(scope) => Ok(()),
                Some(_) => Err(AuthError::Forbidden),
            },
            Role::Sysadmin => Ok(()),
        }
    }
}

/// Authentication or authorization failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AuthError {
    /// Missing or invalid credential.
    #[error("unauthorized")]
    Unauthorized,
    /// Valid credential without permission.
    #[error("forbidden")]
    Forbidden,
    /// Credential belongs to a tenant that is not active.
    #[error("tenant is not active")]
    TenantInactive,
}

/// How the API authenticates requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMode {
    /// Require a credential on every protected route.
    Required,
    /// Explicit local development mode for a loopback listener.
    Disabled,
}

/// OIDC issuer validation settings.
#[derive(Debug, Clone)]
pub struct OidcConfig {
    /// Expected token issuer.
    pub issuer: String,
    /// Expected token audience.
    pub audience: String,
    /// JWKS document URL.
    pub jwks_uri: String,
    /// Maximum age of cached signing keys.
    pub cache_ttl: Duration,
}

#[derive(Clone)]
struct OidcVerifier {
    config: OidcConfig,
    client: reqwest::Client,
    cache: Arc<tokio::sync::RwLock<Option<(Instant, jsonwebtoken::jwk::JwkSet)>>>,
    refresh: Arc<tokio::sync::Mutex<Option<Instant>>>,
}

#[derive(Debug, serde::Deserialize)]
struct OidcClaims {
    sub: String,
    iss: String,
    #[allow(dead_code)]
    aud: serde_json::Value,
    #[allow(dead_code)]
    exp: u64,
}

impl OidcVerifier {
    fn new(config: OidcConfig) -> Self {
        Self {
            config,
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            cache: Arc::new(tokio::sync::RwLock::new(None)),
            refresh: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    async fn verify(&self, token: &str) -> Result<(String, String), AuthError> {
        let header = jsonwebtoken::decode_header(token).map_err(|_| AuthError::Unauthorized)?;
        if !matches!(
            header.alg,
            jsonwebtoken::Algorithm::RS256 | jsonwebtoken::Algorithm::ES256
        ) {
            return Err(AuthError::Unauthorized);
        }
        let kid = header.kid.ok_or(AuthError::Unauthorized)?;
        let key = self.decoding_key(&kid).await?;
        let mut validation = jsonwebtoken::Validation::new(header.alg);
        validation.set_issuer(&[self.config.issuer.as_str()]);
        validation.set_audience(&[self.config.audience.as_str()]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        validation.leeway = 30;
        validation.validate_nbf = true;
        let decoded = jsonwebtoken::decode::<OidcClaims>(token, &key, &validation)
            .map_err(|_| AuthError::Unauthorized)?;
        if decoded.claims.iss != self.config.issuer || decoded.claims.sub.is_empty() {
            return Err(AuthError::Unauthorized);
        }
        Ok((decoded.claims.iss, decoded.claims.sub))
    }

    async fn decoding_key(&self, kid: &str) -> Result<jsonwebtoken::DecodingKey, AuthError> {
        if let Some(key) = self.cached_key(kid).await {
            return Ok(key);
        }
        let mut last_refresh = self.refresh.lock().await;
        if let Some(key) = self.cached_key(kid).await {
            return Ok(key);
        }
        if last_refresh.is_some_and(|at| at.elapsed() < Duration::from_secs(5)) {
            return Err(AuthError::Unauthorized);
        }
        *last_refresh = Some(Instant::now());
        let response = self
            .client
            .get(&self.config.jwks_uri)
            .send()
            .await
            .map_err(|_| AuthError::Unauthorized)?
            .error_for_status()
            .map_err(|_| AuthError::Unauthorized)?;
        let set: jsonwebtoken::jwk::JwkSet =
            response.json().await.map_err(|_| AuthError::Unauthorized)?;
        let key = set
            .find(kid)
            .map(jsonwebtoken::DecodingKey::from_jwk)
            .transpose()
            .map_err(|_| AuthError::Unauthorized)?;
        *self.cache.write().await = Some((Instant::now(), set));
        key.ok_or(AuthError::Unauthorized)
    }

    async fn cached_key(&self, kid: &str) -> Option<jsonwebtoken::DecodingKey> {
        let cache = self.cache.read().await;
        let (fetched_at, set) = cache.as_ref()?;
        if fetched_at.elapsed() > self.config.cache_ttl {
            return None;
        }
        set.find(kid)
            .and_then(|jwk| jsonwebtoken::DecodingKey::from_jwk(jwk).ok())
    }
}

/// Shared authentication service.
#[derive(Clone)]
pub struct AuthService {
    store: Store,
    mode: AuthMode,
    oidc: Option<OidcVerifier>,
    oauth: crate::oauth::OAuthService,
}

impl AuthService {
    /// Builds the service for an explicit authentication mode.
    #[must_use]
    pub fn new(store: Store, mode: AuthMode) -> Self {
        let oauth =
            crate::oauth::OAuthService::new(store.clone(), crate::oauth::OAuthConfig::default());
        Self {
            store,
            mode,
            oidc: None,
            oauth,
        }
    }

    /// Returns whether explicit loopback development authentication is enabled.
    #[must_use]
    pub fn is_disabled(&self) -> bool {
        self.mode == AuthMode::Disabled
    }

    /// Enables OIDC bearer-token validation.
    #[must_use]
    pub fn with_oidc(mut self, config: OidcConfig) -> Self {
        self.oidc = Some(OidcVerifier::new(config));
        self
    }

    /// Configures OAuth authorization-server issuer and key cache settings.
    #[must_use]
    pub fn with_oauth_config(mut self, config: crate::oauth::OAuthConfig) -> Self {
        self.oauth = crate::oauth::OAuthService::new(self.store.clone(), config);
        self
    }

    /// Replaces the OAuth JWKS fetcher, primarily for offline tests.
    #[must_use]
    pub fn with_jwks_fetcher(
        mut self,
        fetcher: std::sync::Arc<dyn crate::oauth::JwksFetcher>,
    ) -> Self {
        self.oauth = self.oauth.with_jwks_fetcher(fetcher);
        self
    }

    /// Replaces the OAuth metadata document fetcher, primarily for offline tests.
    #[must_use]
    pub fn with_metadata_fetcher(
        mut self,
        fetcher: std::sync::Arc<dyn crate::oauth::ClientMetadataFetcher>,
    ) -> Self {
        self.oauth = self.oauth.with_metadata_fetcher(fetcher);
        self
    }

    /// Returns the OAuth authorization server service.
    #[must_use]
    pub fn oauth_service(&self) -> &crate::oauth::OAuthService {
        &self.oauth
    }

    /// Authenticates an Authorization header.
    pub async fn authenticate(&self, authorization: Option<&str>) -> Result<Caller, AuthError> {
        if self.mode == AuthMode::Disabled {
            return Ok(Caller {
                principal_id: LOCAL_PRINCIPAL_ID,
                tenant_id: Some(LOCAL_TENANT_ID),
                app_id: Some(LOCAL_APP_ID),
                role: Role::Member,
                scopes: all_scopes(),
                grant: None,
                capability: None,
                credential_id: None,
                reported_actor: None,
                user_reference: None,
                oauth_client: false,
            });
        }
        let token = authorization
            .and_then(|value| value.strip_prefix("Bearer "))
            .filter(|value| !value.is_empty())
            .ok_or(AuthError::Unauthorized)?;
        if token.starts_with("sapa_") {
            let principal = self
                .store
                .authenticate_oauth_token(&hash_credential(token))
                .await
                .map_err(|_| AuthError::Unauthorized)?
                .ok_or(AuthError::Unauthorized)?;
            if principal.tenant_state != TenantState::Active {
                return Err(AuthError::TenantInactive);
            }
            return Ok(Caller {
                principal_id: principal.principal_id,
                tenant_id: Some(principal.tenant_id),
                app_id: Some(principal.app_id),
                role: Role::Member,
                scopes: principal.scopes.into_iter().collect(),
                grant: None,
                capability: None,
                credential_id: None,
                reported_actor: None,
                user_reference: None,
                oauth_client: true,
            });
        }
        if token.starts_with("sapk_") {
            let principal = self
                .store
                .authenticate_api_key(&hash_credential(token))
                .await
                .map_err(|_| AuthError::Unauthorized)?
                .ok_or(AuthError::Unauthorized)?;
            let role = Role::parse(&principal.role).ok_or(AuthError::Unauthorized)?;
            if principal.tenant_id.is_some() && principal.tenant_state != Some(TenantState::Active)
            {
                return Err(AuthError::TenantInactive);
            }
            return Ok(Caller {
                principal_id: principal.principal_id,
                tenant_id: principal.tenant_id,
                app_id: principal.app_id,
                role,
                scopes: principal.scopes.into_iter().collect(),
                grant: None,
                capability: None,
                credential_id: Some(principal.key_id),
                reported_actor: None,
                user_reference: None,
                oauth_client: false,
            });
        }
        if token.starts_with("sapg_") {
            let grant = self
                .store
                .authenticate_resource_grant(&hash_credential(token))
                .await
                .map_err(|_| AuthError::Unauthorized)?
                .ok_or(AuthError::Unauthorized)?;
            return caller_from_grant(grant);
        }
        let verifier = self.oidc.as_ref().ok_or(AuthError::Unauthorized)?;
        let (issuer, subject) = verifier.verify(token).await?;
        let principal = self
            .store
            .authenticate_oidc_subject(&issuer, &subject)
            .await
            .map_err(|_| AuthError::Unauthorized)?
            .ok_or(AuthError::Unauthorized)?;
        let role = Role::parse(&principal.role).ok_or(AuthError::Unauthorized)?;
        if principal.tenant_id.is_some() && principal.tenant_state != Some(TenantState::Active) {
            return Err(AuthError::TenantInactive);
        }
        Ok(Caller {
            principal_id: principal.principal_id,
            tenant_id: principal.tenant_id,
            app_id: principal.app_id,
            role,
            scopes: principal.scopes.into_iter().collect(),
            grant: None,
            capability: None,
            credential_id: None,
            reported_actor: None,
            user_reference: None,
            oauth_client: false,
        })
    }

    /// Authenticates and consumes a single-use live ticket.
    pub async fn authenticate_ticket(
        &self,
        token: &str,
        resource_kind: ResourceKind,
        resource_id: uuid::Uuid,
        operation: &str,
        origin: Option<&str>,
    ) -> Result<Caller, AuthError> {
        if !token.starts_with("sapt_") {
            return Err(AuthError::Unauthorized);
        }
        let ticket = self
            .store
            .consume_live_ticket(
                &hash_credential(token),
                resource_kind,
                resource_id,
                operation,
                origin,
            )
            .await
            .map_err(|_| AuthError::Unauthorized)?
            .ok_or(AuthError::Unauthorized)?;
        if ticket.tenant_state != Some(TenantState::Active) {
            return Err(AuthError::TenantInactive);
        }
        caller_from_ticket(ticket, operation)
    }

    /// Resolves a non-consuming HTTP recording capability without consuming it.
    pub async fn authenticate_capability(
        &self,
        token: &str,
        resource_kind: ResourceKind,
        resource_id: uuid::Uuid,
        operation: &str,
        origin: Option<&str>,
    ) -> Result<Caller, AuthError> {
        if !token.starts_with("sapt_") {
            return Err(AuthError::Unauthorized);
        }
        let ticket = self
            .store
            .authenticate_capability(
                &hash_credential(token),
                resource_kind,
                resource_id,
                operation,
            )
            .await
            .map_err(|_| AuthError::Unauthorized)?
            .ok_or(AuthError::Unauthorized)?;
        if ticket.tenant_state != Some(TenantState::Active) {
            return Err(AuthError::TenantInactive);
        }
        if ticket.origin.is_some() && ticket.origin.as_deref() != origin {
            return Err(AuthError::Unauthorized);
        }
        caller_from_ticket(ticket, operation)
    }

    /// Ensures rows exist for explicit loopback development mode.
    pub async fn ensure_local_owner(&self) -> Result<(), sap_store::StoreError> {
        if self.mode != AuthMode::Disabled {
            return Ok(());
        }
        self.store
            .ensure_local_owner(LOCAL_TENANT_ID, LOCAL_APP_ID, LOCAL_PRINCIPAL_ID)
            .await
    }

    /// Creates disabled authentication state for integration tests using the local app.
    pub async fn for_local_tests(store: Store) -> Result<Self, sap_store::StoreError> {
        let service = Self::new(store, AuthMode::Disabled);
        service.ensure_local_owner().await?;
        service
            .store
            .allow_destination(LOCAL_APP_ID, "local")
            .await?;
        Ok(service)
    }
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        let (status, error) = match self {
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized"),
            Self::Forbidden => (StatusCode::FORBIDDEN, "forbidden"),
            Self::TenantInactive => (StatusCode::FORBIDDEN, "tenant_inactive"),
        };
        let mut response = (status, Json(serde_json::json!({"error": error}))).into_response();
        if self == Self::Unauthorized {
            response
                .headers_mut()
                .insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        response
    }
}

/// Extractor for the caller inserted by the authentication middleware.
pub struct AuthCaller(pub Caller);

impl<S> FromRequestParts<S> for AuthCaller
where
    S: Send + Sync,
{
    type Rejection = AuthError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<Caller>()
            .cloned()
            .map(Self)
            .ok_or(AuthError::Unauthorized)
    }
}

impl<S> OptionalFromRequestParts<S> for AuthCaller
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &S,
    ) -> Result<Option<Self>, Self::Rejection> {
        Ok(
            <Self as FromRequestParts<S>>::from_request_parts(parts, state)
                .await
                .ok(),
        )
    }
}

fn caller_from_ticket(
    ticket: sap_store::ConsumedTicket,
    operation: &str,
) -> Result<Caller, AuthError> {
    let role = Role::parse(&ticket.role).ok_or(AuthError::Unauthorized)?;
    let grant = match (ticket.grant_id, ticket.expires_in) {
        (Some(id), Some(expires_in)) => Some(GrantBinding {
            id,
            resource_kind: ticket.resource_kind,
            resource_id: ticket.resource_id,
            user_ref: ticket.user_ref.clone().unwrap_or_default(),
            expires_in: Duration::from_secs(u64::try_from(expires_in).unwrap_or(0)),
        }),
        (None, None) => None,
        _ => return Err(AuthError::Unauthorized),
    };
    let capability = CapabilityBinding {
        resource_kind: ticket.resource_kind,
        resource_id: ticket.resource_id,
        operation: operation.to_owned(),
        user_ref: ticket.user_ref.clone(),
    };
    let user_reference = if grant.is_none() {
        ticket.user_ref
    } else {
        None
    };
    Ok(Caller {
        principal_id: ticket.principal_id,
        tenant_id: Some(ticket.owner.tenant_id),
        app_id: Some(ticket.owner.app_id),
        role,
        scopes: ticket.scopes.into_iter().collect(),
        grant,
        capability: Some(capability),
        credential_id: None,
        reported_actor: None,
        user_reference,
        oauth_client: false,
    })
}

/// Builds a caller from a consumed reconnect token.
pub(crate) fn caller_from_reconnect_record(
    record: sap_store::ReconnectTokenRecord,
) -> Result<Caller, AuthError> {
    if record.tenant_state != Some(TenantState::Active) {
        return Err(AuthError::TenantInactive);
    }
    let role = Role::parse(&record.role).ok_or(AuthError::Unauthorized)?;
    let grant = match (record.grant_id, record.expires_in) {
        (Some(id), Some(expires_in)) => Some(GrantBinding {
            id,
            resource_kind: record.resource_kind,
            resource_id: record.resource_id,
            user_ref: record.user_ref.clone().unwrap_or_default(),
            expires_in: Duration::from_secs(u64::try_from(expires_in).unwrap_or(0)),
        }),
        (None, None) => None,
        _ => return Err(AuthError::Unauthorized),
    };
    let capability = CapabilityBinding {
        resource_kind: record.resource_kind,
        resource_id: record.resource_id,
        operation: record.operation.clone(),
        user_ref: record.user_ref.clone(),
    };
    Ok(Caller {
        principal_id: record.principal_id,
        tenant_id: Some(record.owner.tenant_id),
        app_id: Some(record.owner.app_id),
        role,
        scopes: record.scopes.into_iter().collect(),
        grant,
        capability: Some(capability),
        credential_id: None,
        reported_actor: None,
        user_reference: if record.grant_id.is_some() {
            None
        } else {
            record.user_ref
        },
        oauth_client: false,
    })
}

fn caller_from_grant(grant: sap_store::GrantPrincipal) -> Result<Caller, AuthError> {
    if grant.tenant_state != Some(TenantState::Active) {
        return Err(AuthError::TenantInactive);
    }
    let role = Role::parse(&grant.role).ok_or(AuthError::Unauthorized)?;
    let expires_in = Duration::from_secs(u64::try_from(grant.expires_in).unwrap_or(0));
    Ok(Caller {
        principal_id: grant.principal_id,
        tenant_id: Some(grant.owner.tenant_id),
        app_id: Some(grant.owner.app_id),
        role,
        scopes: grant.scopes.into_iter().collect(),
        oauth_client: false,
        grant: Some(GrantBinding {
            id: grant.grant_id,
            resource_kind: grant.resource_kind,
            resource_id: grant.resource_id,
            user_ref: grant.user_ref,
            expires_in,
        }),
        capability: None,
        credential_id: None,
        reported_actor: None,
        user_reference: None,
    })
}

/// Returns all documented app scopes.
#[must_use]
pub fn app_scopes() -> HashSet<String> {
    [
        "audio:write",
        "jobs:read",
        "live:use",
        "snippets:write",
        "tts:use",
        "conversation:use",
        "webhooks:manage",
        "metrics:read",
        "grants:manage",
        "compliance:override",
        "privacy:manage",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

/// Returns the tenant-level credential scopes.
#[must_use]
pub fn tenant_scopes() -> HashSet<String> {
    [
        "apps:manage",
        "clients:manage",
        "usage:read",
        "limits:manage",
        "contacts:manage",
        "messages:send",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

/// Returns all documented credential scopes.
#[must_use]
pub fn all_scopes() -> HashSet<String> {
    let mut scopes = app_scopes();
    scopes.extend(tenant_scopes());
    scopes
}

/// Validates a scope name.
#[must_use]
pub fn valid_scope(scope: &str) -> bool {
    all_scopes().contains(scope)
}

/// Returns all documented admin credential scopes.
#[must_use]
pub fn admin_scopes() -> HashSet<String> {
    ["read_only", "billing", "tenants", "settings", "full"]
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// Validates an admin credential scope.
#[must_use]
pub fn valid_admin_scope(scope: &str) -> bool {
    admin_scopes().contains(scope)
}

/// Validates a non-empty admin scope set and rejects mixing `full` with narrower scopes.
pub fn validate_admin_scopes(scopes: &[String]) -> Result<(), &'static str> {
    if scopes.is_empty() {
        return Err("admin credential requires at least one scope");
    }
    if scopes.iter().any(|scope| !valid_admin_scope(scope)) {
        return Err("unknown admin scope");
    }
    if scopes.iter().any(|scope| scope == "full") && scopes.len() > 1 {
        return Err("full admin scope cannot be combined with other scopes");
    }
    Ok(())
}

/// Generates a high-entropy API key with a recognizable prefix.
#[must_use]
pub fn generate_api_key(prefix: &str) -> String {
    format!(
        "{prefix}{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// Hashes a credential for storage or lookup.
#[must_use]
pub fn hash_credential(credential: &str) -> Vec<u8> {
    Sha256::digest(credential.as_bytes()).to_vec()
}

/// Extracts the bearer value from a raw Authorization header.
#[must_use]
pub fn bearer(value: &str) -> Option<&str> {
    value
        .strip_prefix("Bearer ")
        .filter(|token| !token.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caller(role: Role, scopes: &[&str]) -> Caller {
        Caller {
            principal_id: PrincipalId::new(),
            tenant_id: Some(TenantId::new()),
            app_id: Some(AppId::new()),
            role,
            scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
            grant: None,
            capability: None,
            credential_id: None,
            reported_actor: None,
            user_reference: None,
            oauth_client: false,
        }
    }

    #[test]
    fn credentials_are_random_and_hashed_without_the_raw_value() {
        let first = generate_api_key("sapk_");
        let second = generate_api_key("sapk_");
        assert!(first.starts_with("sapk_"));
        assert_eq!(first.len(), "sapk_".len() + 64);
        assert_ne!(first, second);
        let hash = hash_credential(&first);
        assert_eq!(hash.len(), 32);
        assert!(
            !hash
                .windows(first.len())
                .any(|window| window == first.as_bytes())
        );
        assert_eq!(hash, hash_credential(&first));
    }

    #[test]
    fn tenant_routes_require_tenant_admin_role_and_tenant_scope() {
        let tenant_id = TenantId::new();
        let tenant_admin = Caller {
            principal_id: PrincipalId::new(),
            tenant_id: Some(tenant_id),
            app_id: None,
            role: Role::TenantAdmin,
            scopes: [
                "apps:manage",
                "clients:manage",
                "usage:read",
                "limits:manage",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            grant: None,
            capability: None,
            credential_id: None,
            reported_actor: None,
            user_reference: None,
            oauth_client: false,
        };
        assert_eq!(
            tenant_admin
                .require_tenant_admin(Action::AppsManage)
                .unwrap(),
            tenant_id
        );
        assert!(tenant_admin.require(Action::AudioWrite).is_err());
        assert!(tenant_admin.require(Action::Admin).is_err());

        let narrow_admin = Caller {
            scopes: ["apps:manage".into()].into_iter().collect(),
            ..tenant_admin.clone()
        };
        assert!(
            narrow_admin
                .require_tenant_admin(Action::AppsManage)
                .is_ok()
        );
        assert!(
            narrow_admin
                .require_tenant_admin(Action::ClientsManage)
                .is_err()
        );

        // App and OAuth credentials cannot reach tenant-management actions even if
        // a malformed key carries a tenant scope.
        let app_member = Caller {
            scopes: [
                "apps:manage",
                "clients:manage",
                "usage:read",
                "limits:manage",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            ..caller(Role::Member, &[])
        };
        assert!(app_member.require(Action::AppsManage).is_err());
        assert!(app_member.require_tenant_admin(Action::AppsManage).is_err());
        let oauth = Caller {
            oauth_client: true,
            ..app_member
        };
        assert!(oauth.require(Action::AppsManage).is_err());
        assert!(oauth.require_tenant_admin(Action::AppsManage).is_err());
    }

    #[test]
    fn roles_and_scopes_are_both_required() {
        let member = caller(Role::Member, &["audio:write"]);
        assert!(member.require(Action::AudioWrite).is_ok());
        assert!(member.require(Action::JobsRead).is_err());
        assert!(member.require(Action::Admin).is_err());

        let viewer = caller(Role::Viewer, &[]);
        assert!(viewer.require(Action::JobsRead).is_ok());
        assert!(viewer.require(Action::AudioWrite).is_err());
        assert!(viewer.require(Action::Admin).is_err());

        let admin = Caller {
            role: Role::Sysadmin,
            tenant_id: None,
            app_id: None,
            ..caller(Role::Sysadmin, &[])
        };
        assert!(admin.require(Action::Admin).is_ok());
        assert!(admin.owner().is_err());

        let oauth_admin = Caller {
            oauth_client: true,
            ..caller(Role::Sysadmin, &["apps:manage", "clients:manage"])
        };
        assert!(oauth_admin.require(Action::Admin).is_err());
    }

    #[test]
    fn reporting_scope_requires_scope_and_rejects_grants() {
        let app = caller(Role::Member, &["metrics:read"]);
        let (tenant_id, app_id) = app.reporting_scope().unwrap();
        assert_eq!(Some(tenant_id), app.tenant_id);
        assert_eq!(app_id, app.app_id);

        let no_scope = caller(Role::Member, &["jobs:read"]);
        assert!(no_scope.reporting_scope().is_err());

        let tenant_admin = Caller {
            role: Role::TenantAdmin,
            app_id: None,
            ..caller(Role::TenantAdmin, &["usage:read"])
        };
        let (tenant_id, app_id) = tenant_admin.reporting_scope().unwrap();
        assert_eq!(Some(tenant_id), tenant_admin.tenant_id);
        assert_eq!(app_id, None);

        let tenant_no_scope = Caller {
            role: Role::TenantAdmin,
            app_id: None,
            ..caller(Role::TenantAdmin, &[])
        };
        assert!(tenant_no_scope.reporting_scope().is_err());

        let grant = Caller {
            grant: Some(GrantBinding {
                id: uuid::Uuid::new_v4(),
                resource_kind: ResourceKind::Recording,
                resource_id: uuid::Uuid::new_v4(),
                user_ref: "user".into(),
                expires_in: Duration::from_secs(60),
            }),
            ..app
        };
        assert!(grant.reporting_scope().is_err());
    }
}
