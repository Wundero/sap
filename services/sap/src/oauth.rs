//! OAuth 2.0 client-credentials authorization server.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::body::{Bytes, to_bytes};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, PRAGMA, RETRY_AFTER, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use futures_util::StreamExt;
use jsonwebtoken::jwk::{Jwk, JwkSet};
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use sap_domain::{
    AwsRoleArn, OAUTH_ACCESS_TOKEN_TTL_SECONDS, OAuthClientId, OAuthClientKind, TenantState,
    subject_matches, validate_oauth_algorithm, validate_subject_pattern,
};
use sap_store::{OAuthClientAuthRecord, Store, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

use crate::api::AppState;
use crate::auth::{app_scopes, generate_api_key, hash_credential};

/// Maximum number of failed token requests per minute before invalid responses are throttled.
const FAILED_ATTEMPT_LIMIT: i64 = 20;
/// Maximum JWKS document size accepted from a key URL.
const MAX_JWKS_BYTES: usize = 128 * 1024;
/// Maximum client ID metadata document size accepted from a metadata URL.
const MAX_METADATA_BYTES: usize = 64 * 1024;
/// Default maximum active OAuth clients per app.
const DEFAULT_MAX_CLIENTS_PER_APP: i64 = 100;
/// Default maximum RFC 7591 registrations per app per minute.
const DEFAULT_REGISTRATIONS_PER_MINUTE: i64 = 10;
/// Default lifetime of an unused dynamically registered client (30 days).
const DEFAULT_UNUSED_CLIENT_TTL_SECONDS: i64 = 30 * 24 * 60 * 60;
/// Minimum interval between refreshes that look for a new `kid` at the same URL.
const JWKS_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
/// Maximum configured JWKS cache lifetime.
const MAX_JWKS_CACHE_TTL: Duration = Duration::from_secs(300);
/// RFC 7523 client assertion type.
pub const CLIENT_ASSERTION_TYPE_JWT_BEARER: &str =
    "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";
/// Client assertion type carrying a SigV4-signed AWS STS `GetCallerIdentity` request.
pub const CLIENT_ASSERTION_TYPE_AWS_STS: &str = "urn:sap:oauth:client-assertion-type:aws-sigv4-sts";
/// Fixed STS `GetCallerIdentity` request body signed by AWS role clients.
pub const AWS_STS_GET_CALLER_IDENTITY_BODY: &str = "Action=GetCallerIdentity&Version=2011-06-15";
/// Maximum accepted skew between `X-Amz-Date` and the server clock.
const AWS_STS_TIMESTAMP_SKEW_SECONDS: i64 = 300;
/// Maximum STS response body accepted during verification.
const MAX_STS_RESPONSE_BYTES: u64 = 64 * 1024;

/// Authorization server issuer, key caching, and dynamic registration settings.
#[derive(Debug, Clone)]
pub struct OAuthConfig {
    /// Public issuer URL used in metadata and `private_key_jwt` audience validation.
    pub issuer: String,
    /// Maximum age of a cached JWKS document.
    pub jwks_cache_ttl: Duration,
    /// Optional STS endpoint override for private deployments and tests.
    pub aws_sts_endpoint: Option<String>,
    /// Whether client ID metadata document clients are enabled (off by default).
    pub client_metadata_enabled: bool,
    /// Maximum active OAuth clients per app.
    pub max_clients_per_app: i64,
    /// Maximum RFC 7591 registrations per app per minute.
    pub registrations_per_minute: i64,
    /// Lifetime of an unused dynamically registered client; zero disables automatic expiry.
    pub unused_client_ttl_seconds: i64,
}

impl Default for OAuthConfig {
    fn default() -> Self {
        Self {
            issuer: "https://sap.local".into(),
            jwks_cache_ttl: Duration::from_secs(60),
            aws_sts_endpoint: None,
            client_metadata_enabled: false,
            max_clients_per_app: DEFAULT_MAX_CLIENTS_PER_APP,
            registrations_per_minute: DEFAULT_REGISTRATIONS_PER_MINUTE,
            unused_client_ttl_seconds: DEFAULT_UNUSED_CLIENT_TTL_SECONDS,
        }
    }
}

/// Token endpoint request fields documented in OpenAPI; the handler parses
/// `application/x-www-form-urlencoded` directly to support all client authentication methods.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OAuthTokenRequest {
    /// Only `client_credentials` is supported.
    pub grant_type: String,
    /// Requested space-delimited scopes, bounded by the client's allowed scopes.
    #[serde(default)]
    pub scope: Option<String>,
    /// Client identifier for body-authenticated clients.
    #[serde(default)]
    pub client_id: Option<String>,
    /// Client secret for `client_secret_post`.
    #[serde(default)]
    pub client_secret: Option<String>,
    /// `urn:ietf:params:oauth:client-assertion-type:jwt-bearer` or
    /// `urn:sap:oauth:client-assertion-type:aws-sigv4-sts`.
    #[serde(default)]
    pub client_assertion_type: Option<String>,
    /// Signed client assertion, trusted workload OIDC token, or AWS STS assertion JSON.
    #[serde(default)]
    pub client_assertion: Option<String>,
}

/// Successful token endpoint response.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OAuthTokenResponse {
    /// Opaque bearer access token.
    pub access_token: String,
    /// Always `Bearer`.
    pub token_type: String,
    /// Token lifetime in seconds.
    pub expires_in: u64,
    /// Space-delimited granted scopes.
    pub scope: String,
}

/// Authorization server metadata response (RFC 8414).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OAuthAuthorizationServerMetadata {
    /// Issuer identifier.
    pub issuer: String,
    /// Token endpoint URL.
    pub token_endpoint: String,
    /// Dynamic client registration endpoint URL (RFC 7591).
    pub registration_endpoint: String,
    /// Supported grant types.
    pub grant_types_supported: Vec<String>,
    /// Supported token endpoint authentication methods.
    pub token_endpoint_auth_methods_supported: Vec<String>,
    /// Supported scopes.
    pub scopes_supported: Vec<String>,
    /// Response types (empty because only client credentials are supported).
    pub response_types_supported: Vec<String>,
    /// Whether client ID metadata document clients are enabled.
    pub client_id_metadata_document_supported: bool,
}

#[derive(Debug, Serialize)]
struct OAuthErrorResponse {
    error: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_description: Option<String>,
}

/// Outcome of an OAuth token request.
#[derive(Debug)]
pub(crate) struct TokenFailure {
    status: StatusCode,
    error: &'static str,
    description: Option<String>,
    auth_failure: bool,
    basic_challenge: bool,
}

impl TokenFailure {
    fn invalid_request(description: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            error: "invalid_request",
            description: Some(description.into()),
            auth_failure: false,
            basic_challenge: false,
        }
    }

    fn invalid_client(description: impl Into<String>, basic_auth: bool) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            error: "invalid_client",
            description: Some(description.into()),
            auth_failure: true,
            basic_challenge: basic_auth,
        }
    }

    fn invalid_scope(description: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            error: "invalid_scope",
            description: Some(description.into()),
            auth_failure: false,
            basic_challenge: false,
        }
    }

    fn unsupported_grant_type(description: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            error: "unsupported_grant_type",
            description: Some(description.into()),
            auth_failure: false,
            basic_challenge: false,
        }
    }

    fn temporarily_unavailable() -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            error: "temporarily_unavailable",
            description: Some("too many failed token requests".into()),
            auth_failure: false,
            basic_challenge: false,
        }
    }

    pub(crate) fn is_auth_failure(&self) -> bool {
        self.auth_failure
    }

    fn into_response(self) -> Response {
        let mut response = (
            self.status,
            Json(OAuthErrorResponse {
                error: self.error,
                error_description: self.description,
            }),
        )
            .into_response();
        no_store(&mut response);
        if self.basic_challenge {
            response.headers_mut().insert(
                WWW_AUTHENTICATE,
                HeaderValue::from_static("Basic realm=\"sap\""),
            );
        }
        if self.status == StatusCode::TOO_MANY_REQUESTS {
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

/// Fetches a JWKS document from a key URL.
#[async_trait::async_trait]
pub trait JwksFetcher: Send + Sync {
    /// Fetches and parses a JWKS document.
    async fn fetch_jwks(&self, url: &str) -> Result<JwkSet, String>;
}

/// Default SSRF-safe fetcher: HTTPS only, public addresses only, no redirects, bounded size/time.
pub struct SafeJwksFetcher {
    timeout: Duration,
    max_bytes: usize,
    allow_loopback_test: bool,
}

impl Default for SafeJwksFetcher {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(5),
            max_bytes: MAX_JWKS_BYTES,
            allow_loopback_test: false,
        }
    }
}

impl SafeJwksFetcher {
    /// Creates a production fetcher.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

fn ipv4_forbidden(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || ip.is_multicast()
        || a == 0
        || a >= 240
        || (a == 100 && (64..=127).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 0 && c == 2)
        || (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
}

fn ip_forbidden(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ipv4_forbidden(ip),
        IpAddr::V6(ip) => ipv6_forbidden(ip),
    }
}

fn ipv6_forbidden(ip: Ipv6Addr) -> bool {
    let segments = ip.segments();
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_unique_local()
        || ip.is_unicast_link_local()
        || ip.is_multicast()
        || (segments[0] == 0x2001 && segments[1] == 0x0db8)
        || ip.to_ipv4_mapped().is_some_and(ipv4_forbidden)
}

fn validate_key_url(url: &str) -> Result<reqwest::Url, String> {
    let parsed = reqwest::Url::parse(url).map_err(|_| "key URL is not a valid URL".to_owned())?;
    if parsed.scheme() != "https" {
        return Err("key URL must use https".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("key URL must not contain credentials".into());
    }
    if parsed.fragment().is_some() {
        return Err("key URL must not contain a fragment".into());
    }
    if parsed.port().is_some_and(|port| port != 443) {
        return Err("key URL must use the default https port".into());
    }
    if parsed.host().is_none() {
        return Err("key URL must include a host".into());
    }
    Ok(parsed)
}

async fn validate_public_resolution(
    url: &reqwest::Url,
    allow_loopback_test: bool,
) -> Result<(String, Vec<SocketAddr>), String> {
    let host = url
        .host_str()
        .ok_or_else(|| "key URL must include a host".to_owned())?
        .to_owned();
    let port = url.port().unwrap_or(443);
    let addresses: Vec<SocketAddr> = match url.host() {
        Some(url::Host::Ipv4(ip)) => vec![SocketAddr::new(IpAddr::V4(ip), port)],
        Some(url::Host::Ipv6(ip)) => vec![SocketAddr::new(IpAddr::V6(ip), port)],
        Some(url::Host::Domain(_)) => tokio::time::timeout(
            Duration::from_secs(3),
            tokio::net::lookup_host((host.as_str(), port)),
        )
        .await
        .map_err(|_| "key URL host resolution timed out".to_owned())?
        .map_err(|_| "key URL host could not be resolved".to_owned())?
        .collect(),
        None => return Err("key URL must include a host".into()),
    };
    if addresses.is_empty() {
        return Err("key URL host could not be resolved".into());
    }
    if !allow_loopback_test && addresses.iter().any(|address| ip_forbidden(address.ip())) {
        return Err("key URL resolves to a non-public address".into());
    }
    Ok((host, addresses))
}

#[async_trait::async_trait]
impl JwksFetcher for SafeJwksFetcher {
    async fn fetch_jwks(&self, url: &str) -> Result<JwkSet, String> {
        let parsed = if self.allow_loopback_test {
            reqwest::Url::parse(url).map_err(|_| "key URL is not a valid URL".to_owned())?
        } else {
            validate_key_url(url)?
        };
        let (host, addresses) =
            validate_public_resolution(&parsed, self.allow_loopback_test).await?;
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(self.timeout)
            .connect_timeout(self.timeout.min(Duration::from_secs(3)));
        if !matches!(parsed.host(), Some(url::Host::Ipv4(_) | url::Host::Ipv6(_))) {
            builder = builder.resolve_to_addrs(&host, &addresses);
        }
        let client = builder
            .build()
            .map_err(|_| "key URL client could not be created".to_owned())?;
        let response = client
            .get(parsed)
            .send()
            .await
            .map_err(|_| "key URL request failed".to_owned())?;
        if response.status().is_redirection() {
            return Err("key URL redirects are not allowed".into());
        }
        if !response.status().is_success() {
            return Err(format!(
                "key URL returned HTTP {}",
                response.status().as_u16()
            ));
        }
        if response
            .content_length()
            .is_some_and(|length| length > self.max_bytes as u64)
        {
            return Err("key URL response is too large".into());
        }
        let mut body = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| "key URL response failed".to_owned())?;
            if body.len().saturating_add(chunk.len()) > self.max_bytes {
                return Err("key URL response is too large".into());
            }
            body.extend_from_slice(&chunk);
        }
        let value: Value = serde_json::from_slice(&body)
            .map_err(|_| "key URL did not return a valid JWKS document".to_owned())?;
        if value
            .get("keys")
            .and_then(Value::as_array)
            .is_some_and(|keys| {
                keys.iter().any(|key| {
                    key.get("d").is_some()
                        || key.get("p").is_some()
                        || key.get("q").is_some()
                        || key.get("k").is_some()
                })
            })
        {
            return Err("key URL returned private key material".into());
        }
        serde_json::from_value::<JwkSet>(value)
            .map_err(|_| "key URL did not return a valid JWKS document".to_owned())
    }
}

/// Fetches a client ID metadata document from a client-provided URL.
#[async_trait::async_trait]
pub trait ClientMetadataFetcher: Send + Sync {
    /// Fetches and parses a client metadata document.
    async fn fetch_metadata(&self, url: &str) -> Result<Value, String>;
}

/// Default SSRF-safe metadata fetcher: HTTPS only, public addresses only, no redirects,
/// bounded response size and request time.
pub struct SafeClientMetadataFetcher {
    timeout: Duration,
    max_bytes: usize,
    allow_loopback_test: bool,
}

impl Default for SafeClientMetadataFetcher {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(5),
            max_bytes: MAX_METADATA_BYTES,
            allow_loopback_test: false,
        }
    }
}

impl SafeClientMetadataFetcher {
    /// Creates a production metadata fetcher.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait::async_trait]
impl ClientMetadataFetcher for SafeClientMetadataFetcher {
    async fn fetch_metadata(&self, url: &str) -> Result<Value, String> {
        let parsed = if self.allow_loopback_test {
            reqwest::Url::parse(url).map_err(|_| "metadata URL is not a valid URL".to_owned())?
        } else {
            validate_key_url(url).map_err(|error| error.replace("key URL", "metadata URL"))?
        };
        let (host, addresses) = validate_public_resolution(&parsed, self.allow_loopback_test)
            .await
            .map_err(|error| error.replace("key URL", "metadata URL"))?;
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(self.timeout)
            .connect_timeout(self.timeout.min(Duration::from_secs(3)));
        if !matches!(parsed.host(), Some(url::Host::Ipv4(_) | url::Host::Ipv6(_))) {
            builder = builder.resolve_to_addrs(&host, &addresses);
        }
        let client = builder
            .build()
            .map_err(|_| "metadata URL client could not be created".to_owned())?;
        let response = client
            .get(parsed)
            .send()
            .await
            .map_err(|_| "metadata URL request failed".to_owned())?;
        if response.status().is_redirection() {
            return Err("metadata URL redirects are not allowed".into());
        }
        if !response.status().is_success() {
            return Err(format!(
                "metadata URL returned HTTP {}",
                response.status().as_u16()
            ));
        }
        if response
            .content_length()
            .is_some_and(|length| length > self.max_bytes as u64)
        {
            return Err("metadata URL response is too large".into());
        }
        let mut body = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| "metadata URL response failed".to_owned())?;
            if body.len().saturating_add(chunk.len()) > self.max_bytes {
                return Err("metadata URL response is too large".into());
            }
            body.extend_from_slice(&chunk);
        }
        let value: Value = serde_json::from_slice(&body)
            .map_err(|_| "metadata URL did not return valid JSON".to_owned())?;
        if !value.is_object() {
            return Err("metadata URL must return a JSON object".into());
        }
        Ok(value)
    }
}

#[derive(Clone)]
struct CachedJwks {
    fetched_at: Instant,
    set: JwkSet,
}

/// Runtime OAuth client authentication and token issuance.
#[derive(Clone)]
pub struct OAuthService {
    store: Store,
    config: OAuthConfig,
    fetcher: Arc<dyn JwksFetcher>,
    metadata_fetcher: Arc<dyn ClientMetadataFetcher>,
    jwks_cache: Arc<tokio::sync::RwLock<HashMap<String, CachedJwks>>>,
    jwks_refresh: Arc<tokio::sync::Mutex<HashMap<String, Instant>>>,
    jwks_lock: Arc<tokio::sync::Mutex<()>>,
    sts_client: reqwest::Client,
}

impl OAuthService {
    /// Creates the service with the default safe JWKS and metadata fetchers.
    #[must_use]
    pub fn new(store: Store, config: OAuthConfig) -> Self {
        Self {
            store,
            config: OAuthConfig {
                jwks_cache_ttl: config.jwks_cache_ttl.min(MAX_JWKS_CACHE_TTL),
                ..config
            },
            fetcher: Arc::new(SafeJwksFetcher::new()),
            metadata_fetcher: Arc::new(SafeClientMetadataFetcher::new()),
            jwks_cache: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            jwks_refresh: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            jwks_lock: Arc::new(tokio::sync::Mutex::new(())),
            sts_client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(5))
                .connect_timeout(Duration::from_secs(3))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        }
    }

    /// Replaces the JWKS fetcher (used by tests to inject an offline issuer document).
    #[must_use]
    pub fn with_jwks_fetcher(mut self, fetcher: Arc<dyn JwksFetcher>) -> Self {
        self.fetcher = fetcher;
        self
    }

    /// Replaces the metadata document fetcher (used by tests to inject offline metadata).
    #[must_use]
    pub fn with_metadata_fetcher(mut self, fetcher: Arc<dyn ClientMetadataFetcher>) -> Self {
        self.metadata_fetcher = fetcher;
        self
    }

    /// Returns whether client ID metadata document clients are enabled.
    #[must_use]
    pub fn client_metadata_enabled(&self) -> bool {
        self.config.client_metadata_enabled
    }

    /// Returns the dynamic registration limits.
    #[must_use]
    pub(crate) fn registration_limits(&self) -> sap_store::RegistrationLimits {
        sap_store::RegistrationLimits {
            max_clients_per_app: self.config.max_clients_per_app.max(1),
            registrations_per_minute: self.config.registrations_per_minute.max(1),
        }
    }

    /// Returns the configured unused-client lifetime, when expiration is enabled.
    #[must_use]
    pub(crate) fn unused_client_ttl_seconds(&self) -> Option<i64> {
        (self.config.unused_client_ttl_seconds > 0).then_some(self.config.unused_client_ttl_seconds)
    }

    /// Fetches a client ID metadata document with SSRF and size/time protections.
    pub(crate) async fn fetch_client_metadata(&self, url: &str) -> Result<Value, String> {
        validate_configured_key_url(url)
            .map_err(|error| error.replace("key URL", "metadata URL"))?;
        self.metadata_fetcher.fetch_metadata(url).await
    }

    /// Returns the configured issuer with no trailing slash.
    #[must_use]
    pub fn issuer(&self) -> &str {
        self.config.issuer.trim_end_matches('/')
    }

    /// Returns the token endpoint URL.
    #[must_use]
    pub fn token_endpoint(&self) -> String {
        format!("{}/oauth/token", self.issuer())
    }

    /// Returns authorization server metadata.
    #[must_use]
    pub fn metadata(&self) -> OAuthAuthorizationServerMetadata {
        let mut scopes: Vec<String> = app_scopes().into_iter().collect();
        scopes.sort();
        OAuthAuthorizationServerMetadata {
            issuer: self.issuer().to_owned(),
            token_endpoint: self.token_endpoint(),
            registration_endpoint: format!("{}/oauth/register", self.issuer()),
            grant_types_supported: vec!["client_credentials".into()],
            token_endpoint_auth_methods_supported: vec![
                "client_secret_basic".into(),
                "client_secret_post".into(),
                "private_key_jwt".into(),
            ],
            scopes_supported: scopes,
            response_types_supported: Vec::new(),
            client_id_metadata_document_supported: self.config.client_metadata_enabled,
        }
    }

    /// Authenticates a client and issues a client-credentials token.
    pub(crate) async fn exchange(
        &self,
        headers: &HeaderMap,
        form: &HashMap<String, String>,
    ) -> Result<OAuthTokenResponse, TokenFailure> {
        let grant_type = form
            .get("grant_type")
            .map(String::as_str)
            .ok_or_else(|| TokenFailure::invalid_request("grant_type is required"))?;
        if grant_type != "client_credentials" {
            let description = match grant_type {
                "authorization_code" => {
                    "authorization_code grant and browser redirect flows are not supported; only client_credentials is supported"
                }
                "refresh_token" => {
                    "refresh_token grant is not supported; only client_credentials is supported"
                }
                _ => {
                    "only client_credentials is supported; browser redirect flows are not supported"
                }
            };
            return Err(TokenFailure::unsupported_grant_type(description));
        }
        let basic = parse_basic_auth(headers)?;
        let form_client_id = form.get("client_id").map(String::as_str);
        let form_secret = form.get("client_secret").map(String::as_str);
        let basic_auth = basic.is_some();
        if let Some((basic_id, _)) = &basic
            && (form_secret.is_some()
                || form_client_id.is_some_and(|candidate| candidate != basic_id.as_str()))
        {
            return Err(TokenFailure::invalid_request(
                "use exactly one client authentication method",
            ));
        }
        let (client_id_raw, basic_secret) = match basic {
            Some((id, secret)) => (id, Some(secret)),
            None => (
                form_client_id
                    .ok_or_else(|| TokenFailure::invalid_client("client_id is required", false))?
                    .to_owned(),
                None,
            ),
        };
        let client_uuid = uuid::Uuid::parse_str(&client_id_raw).ok();
        let client_id = client_uuid.map(OAuthClientId);
        let record = match client_id {
            Some(client_id) => self
                .store
                .oauth_client_auth_record(client_id)
                .await
                .map_err(|_| TokenFailure::invalid_client("client lookup failed", basic_auth))?,
            None if self.config.client_metadata_enabled
                && client_id_raw.starts_with("https://") =>
            {
                self.store
                    .oauth_client_auth_record_by_external_id(&client_id_raw)
                    .await
                    .map_err(|_| TokenFailure::invalid_client("client lookup failed", basic_auth))?
            }
            None => None,
        }
        .ok_or_else(|| TokenFailure::invalid_client("unknown client", basic_auth))?;
        let client_id = record.client.id;
        if record.client.revoked_at.is_some()
            || record.client.expired
            || record.tenant_state != TenantState::Active
        {
            return Err(TokenFailure::invalid_client(
                "client or tenant is not active",
                basic_auth,
            ));
        }
        match record.client.client_type {
            OAuthClientKind::AwsRole => {
                if basic_auth || form_secret.is_some() || form.contains_key("client_secret") {
                    return Err(TokenFailure::invalid_request(
                        "aws_role clients must not send a client secret",
                    ));
                }
                let assertion_type = form
                    .get("client_assertion_type")
                    .map(String::as_str)
                    .ok_or_else(|| {
                        TokenFailure::invalid_client("client_assertion_type is required", false)
                    })?;
                if assertion_type != CLIENT_ASSERTION_TYPE_AWS_STS {
                    return Err(TokenFailure::invalid_client(
                        "unsupported client_assertion_type",
                        false,
                    ));
                }
                let assertion = form
                    .get("client_assertion")
                    .map(String::as_str)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| {
                        TokenFailure::invalid_client("client_assertion is required", false)
                    })?;
                self.verify_aws_role_assertion(&record, assertion)
                    .await
                    .map_err(|message| TokenFailure::invalid_client(message, false))?;
            }
            OAuthClientKind::Secret => {
                if form.contains_key("client_assertion")
                    || form.contains_key("client_assertion_type")
                {
                    return Err(TokenFailure::invalid_request(
                        "secret clients must not send a client assertion",
                    ));
                }
                let post_secret = form_secret.filter(|secret| !secret.is_empty());
                if basic_secret.is_some() && post_secret.is_some() {
                    return Err(TokenFailure::invalid_request(
                        "use exactly one client authentication method",
                    ));
                }
                let secret = basic_secret
                    .or_else(|| post_secret.map(str::to_owned))
                    .filter(|secret| !secret.is_empty())
                    .ok_or_else(|| {
                        TokenFailure::invalid_client("client secret is required", basic_auth)
                    })?;
                let valid = self
                    .store
                    .authenticate_oauth_secret(client_id, &hash_credential(&secret))
                    .await
                    .map_err(|_| {
                        TokenFailure::invalid_client("client lookup failed", basic_auth)
                    })?;
                if !valid {
                    return Err(TokenFailure::invalid_client(
                        "invalid client secret",
                        basic_auth,
                    ));
                }
            }
            OAuthClientKind::PrivateKeyJwt | OAuthClientKind::Workload => {
                if basic_secret.is_some() || form_secret.is_some() {
                    return Err(TokenFailure::invalid_request(
                        "assertion clients must not send a client secret",
                    ));
                }
                let assertion_type = form
                    .get("client_assertion_type")
                    .map(String::as_str)
                    .ok_or_else(|| {
                        TokenFailure::invalid_client(
                            "client_assertion_type is required",
                            basic_auth,
                        )
                    })?;
                if assertion_type != CLIENT_ASSERTION_TYPE_JWT_BEARER {
                    return Err(TokenFailure::invalid_client(
                        "unsupported client_assertion_type",
                        basic_auth,
                    ));
                }
                let assertion = form
                    .get("client_assertion")
                    .map(String::as_str)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| {
                        TokenFailure::invalid_client("client_assertion is required", basic_auth)
                    })?;
                self.verify_assertion(&record, assertion)
                    .await
                    .map_err(|message| TokenFailure::invalid_client(message, basic_auth))?;
            }
        }
        let scopes = self.resolve_scopes(&record, form.get("scope").map(String::as_str))?;
        let principal_id = self
            .store
            .app_principal(record.client.app_id)
            .await
            .map_err(|_| TokenFailure::invalid_client("client app has no principal", basic_auth))?
            .ok_or_else(|| {
                TokenFailure::invalid_client("client app has no principal", basic_auth)
            })?;
        let token = generate_api_key("sapa_");
        let token_hash = hash_credential(&token);
        self.store
            .issue_oauth_token(
                uuid::Uuid::now_v7(),
                &token_hash,
                client_id,
                principal_id,
                record.client.tenant_id,
                record.client.app_id,
                &scopes,
                OAUTH_ACCESS_TOKEN_TTL_SECONDS,
                self.unused_client_ttl_seconds(),
            )
            .await
            .map_err(|error| match error {
                StoreError::Forbidden(_) => {
                    TokenFailure::invalid_client("client or tenant is not active", basic_auth)
                }
                _ => TokenFailure::invalid_client("token issuance failed", basic_auth),
            })?;
        Ok(OAuthTokenResponse {
            access_token: token,
            token_type: "Bearer".into(),
            expires_in: u64::try_from(OAUTH_ACCESS_TOKEN_TTL_SECONDS).unwrap_or(900),
            scope: scopes.join(" "),
        })
    }

    fn resolve_scopes(
        &self,
        record: &OAuthClientAuthRecord,
        requested: Option<&str>,
    ) -> Result<Vec<String>, TokenFailure> {
        let allowed: HashSet<&str> = record
            .client
            .allowed_scopes
            .iter()
            .map(String::as_str)
            .collect();
        let Some(requested) = requested else {
            return Ok(record.client.allowed_scopes.clone());
        };
        let mut scopes = Vec::new();
        let mut seen = HashSet::new();
        for scope in requested.split_whitespace() {
            if !allowed.contains(scope) || !crate::auth::valid_scope(scope) {
                return Err(TokenFailure::invalid_scope(format!(
                    "scope is not allowed for this client: {scope}"
                )));
            }
            if seen.insert(scope) {
                scopes.push(scope.to_owned());
            }
        }
        Ok(scopes)
    }

    async fn verify_assertion(
        &self,
        record: &OAuthClientAuthRecord,
        assertion: &str,
    ) -> Result<(), String> {
        let header = jsonwebtoken::decode_header(assertion)
            .map_err(|_| "invalid client assertion".to_owned())?;
        let alg_name = algorithm_name(header.alg);
        if !validate_oauth_algorithm(alg_name)
            || !record
                .client
                .allowed_algorithms
                .iter()
                .any(|allowed| allowed == alg_name)
        {
            return Err("client assertion algorithm is not allowed".into());
        }
        let kid = header
            .kid
            .as_deref()
            .filter(|kid| !kid.is_empty())
            .ok_or_else(|| "client assertion kid is required".to_owned())?;

        let assertion_client_id = record
            .client
            .external_client_id
            .clone()
            .unwrap_or_else(|| record.client.id.to_string());
        let (expected_issuer, expected_audiences, max_lifetime) = match record.client.client_type {
            OAuthClientKind::PrivateKeyJwt => (
                assertion_client_id.clone(),
                vec![
                    self.issuer().to_owned(),
                    self.token_endpoint(),
                    format!("{}/", self.issuer()),
                ],
                Duration::from_secs(600),
            ),
            OAuthClientKind::Workload => (
                record
                    .client
                    .workload_issuer
                    .clone()
                    .ok_or_else(|| "workload issuer is not configured".to_owned())?,
                vec![
                    record
                        .client
                        .workload_audience
                        .clone()
                        .ok_or_else(|| "workload audience is not configured".to_owned())?,
                ],
                Duration::from_secs(24 * 60 * 60),
            ),
            OAuthClientKind::AwsRole => {
                return Err("aws_role clients use the AWS STS assertion type".into());
            }
            OAuthClientKind::Secret => return Err("secret client cannot use assertions".into()),
        };
        let key = self.signing_key(record, kid, alg_name).await?;
        let mut validation = Validation::new(header.alg);
        validation.set_issuer(&[expected_issuer.as_str()]);
        let audiences: Vec<&str> = expected_audiences.iter().map(String::as_str).collect();
        validation.set_audience(&audiences);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        validation.leeway = 60;
        validation.validate_nbf = true;
        let decoded = jsonwebtoken::decode::<AssertionClaims>(assertion, &key, &validation)
            .map_err(|_| "invalid client assertion".to_owned())?;
        let claims = decoded.claims;
        if claims.iss != expected_issuer {
            return Err("client assertion issuer mismatch".into());
        }
        if claims.sub.is_empty() || claims.sub.len() > 512 {
            return Err("client assertion subject is invalid".into());
        }
        let now = unix_now();
        if claims.exp <= now {
            return Err("client assertion is expired".into());
        }
        let max_exp = now.saturating_add(i64::try_from(max_lifetime.as_secs()).unwrap_or(i64::MAX));
        if claims.exp > max_exp {
            return Err("client assertion lifetime is too long".into());
        }
        if claims.iat.is_some_and(|iat| iat > now + 60) {
            return Err("client assertion iat is in the future".into());
        }
        if record.client.client_type == OAuthClientKind::PrivateKeyJwt
            && claims.sub != assertion_client_id
        {
            return Err("client assertion subject must equal client_id".into());
        }
        if record.client.client_type == OAuthClientKind::Workload {
            let subject = claims.sub.as_str();
            if !record
                .client
                .workload_subject_patterns
                .iter()
                .any(|pattern| {
                    validate_subject_pattern(pattern).is_ok() && subject_matches(pattern, subject)
                })
            {
                return Err("workload subject is not trusted".into());
            }
        }
        let jti = claims
            .jti
            .as_deref()
            .filter(|jti| !jti.is_empty() && jti.len() <= 256)
            .ok_or_else(|| "client assertion jti is required".to_owned())?;
        let replay_expiry = claims.exp.saturating_add(60);
        let fresh = self
            .store
            .record_oauth_replay(record.client.id, jti, replay_expiry)
            .await
            .map_err(|_| "replay check failed".to_owned())?;
        if !fresh {
            return Err("client assertion was already used".into());
        }
        Ok(())
    }

    async fn verify_aws_role_assertion(
        &self,
        record: &OAuthClientAuthRecord,
        assertion: &str,
    ) -> Result<(), String> {
        let role_arn = record
            .client
            .aws_role_arn
            .as_deref()
            .ok_or_else(|| "aws_role client has no configured role ARN".to_owned())?;
        let role = AwsRoleArn::parse(role_arn)?;
        let assertion: AwsStsAssertion = serde_json::from_str(assertion)
            .map_err(|_| "invalid AWS STS client assertion".to_owned())?;
        let parsed = parse_aws_sts_assertion(&assertion)?;
        let now = unix_now();
        if now.saturating_sub(parsed.timestamp) > AWS_STS_TIMESTAMP_SKEW_SECONDS
            || parsed.timestamp.saturating_sub(now) > AWS_STS_TIMESTAMP_SKEW_SECONDS
        {
            return Err("AWS request timestamp is outside the allowed window".into());
        }
        let (endpoint, _) = self.aws_sts_endpoint(&role, &parsed.credential.region)?;
        let security_token = assertion
            .headers
            .get("x-amz-security-token")
            .map(String::as_str)
            .unwrap_or_default();
        let replay_digest =
            hash_credential(&format!("{}\n{security_token}", assertion.authorization));
        let jti = format!(
            "aws-sts:{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(replay_digest)
        );
        let replay_expiry = parsed
            .timestamp
            .saturating_add(AWS_STS_TIMESTAMP_SKEW_SECONDS)
            .saturating_add(60);
        let fresh = self
            .store
            .record_oauth_replay(record.client.id, &jti, replay_expiry)
            .await
            .map_err(|_| "AWS STS replay check failed".to_owned())?;
        if !fresh {
            return Err("AWS STS assertion was already used".into());
        }
        let verified = async {
            let mut request = self
                .sts_client
                .post(endpoint)
                .header("authorization", &assertion.authorization);
            for (name, value) in &assertion.headers {
                request = request.header(name.as_str(), value.as_str());
            }
            let response = request
                .body(AWS_STS_GET_CALLER_IDENTITY_BODY)
                .send()
                .await
                .map_err(|_| "AWS STS verification request failed".to_owned())?;
            if !response.status().is_success() {
                return Err("AWS STS did not validate the role credentials".to_owned());
            }
            if response
                .content_length()
                .is_some_and(|length| length > MAX_STS_RESPONSE_BYTES)
            {
                return Err("AWS STS response is too large".to_owned());
            }
            let body = response
                .bytes()
                .await
                .map_err(|_| "AWS STS response could not be read".to_owned())?;
            if body.len() as u64 > MAX_STS_RESPONSE_BYTES {
                return Err("AWS STS response is too large".to_owned());
            }
            let identity = parse_sts_identity(&body)?;
            if identity.account != role.account {
                return Err("AWS STS caller account does not match the role".to_owned());
            }
            role.matches_assumed_role(&identity.arn)?;
            Ok(())
        }
        .await;
        if let Err(error) = verified {
            let _ = self.store.remove_oauth_replay(record.client.id, &jti).await;
            return Err(error);
        }
        Ok(())
    }

    fn aws_sts_endpoint(
        &self,
        role: &AwsRoleArn,
        region: &str,
    ) -> Result<(String, String), String> {
        if let Some(endpoint) = self.config.aws_sts_endpoint.as_deref() {
            let url = reqwest::Url::parse(endpoint)
                .map_err(|_| "configured AWS STS endpoint is invalid".to_owned())?;
            if !matches!(url.scheme(), "https" | "http") {
                return Err("configured AWS STS endpoint must use HTTP".into());
            }
            if !url.username().is_empty() || url.password().is_some() {
                return Err("configured AWS STS endpoint must not contain credentials".into());
            }
            if url.query().is_some() || url.fragment().is_some() {
                return Err(
                    "configured AWS STS endpoint must not contain query or fragment".into(),
                );
            }
            if !matches!(url.path(), "" | "/") {
                return Err("configured AWS STS endpoint must be an origin".into());
            }
            let host = url
                .host_str()
                .ok_or_else(|| "configured AWS STS endpoint has no host".to_owned())?;
            let host_header = match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_owned(),
            };
            let target = format!("{}://{host_header}/", url.scheme());
            return Ok((target, host_header));
        }
        let suffix = match role.partition.as_str() {
            "aws" | "aws-us-gov" => "amazonaws.com",
            "aws-cn" => "amazonaws.com.cn",
            "aws-iso" => "c2s.ic.gov",
            "aws-iso-b" => "sc2s.sgov.gov",
            "aws-iso-e" => "cloud.adc-e.uk",
            "aws-iso-f" => "csp.hci.ic.gov",
            _ => return Err("unsupported AWS partition for STS".into()),
        };
        let host = format!("sts.{region}.{suffix}");
        Ok((format!("https://{host}/"), host))
    }

    async fn signing_key(
        &self,
        record: &OAuthClientAuthRecord,
        kid: &str,
        alg_name: &str,
    ) -> Result<DecodingKey, String> {
        if record.client.client_type == OAuthClientKind::PrivateKeyJwt {
            if let Some(key_row) = record
                .client
                .keys
                .iter()
                .find(|key| key.kid == kid && key.alg == alg_name)
            {
                let jwk: Jwk = serde_json::from_value(key_row.jwk.clone())
                    .map_err(|_| "registered signing key is invalid".to_owned())?;
                validate_public_jwk(&jwk, alg_name)?;
                return DecodingKey::from_jwk(&jwk)
                    .map_err(|_| "registered signing key is unusable".to_owned());
            }
            if let Some(url) = record.client.jwks_url.as_deref() {
                return self.key_from_url(url, kid, alg_name).await;
            }
            return Err("client assertion kid is not registered".into());
        }
        let url = record
            .client
            .jwks_url
            .as_deref()
            .ok_or_else(|| "workload JWKS URL is not configured".to_owned())?;
        self.key_from_url(url, kid, alg_name).await
    }

    async fn key_from_url(
        &self,
        url: &str,
        kid: &str,
        alg_name: &str,
    ) -> Result<DecodingKey, String> {
        if let Some(key) = self.cached_key(url, kid, alg_name).await? {
            return Ok(key);
        }
        let _guard = self.jwks_lock.lock().await;
        if let Some(key) = self.cached_key(url, kid, alg_name).await? {
            return Ok(key);
        }
        {
            let mut refresh = self.jwks_refresh.lock().await;
            let now = Instant::now();
            let last = refresh.get(url).copied();
            if last.is_some_and(|at| now.duration_since(at) < JWKS_REFRESH_INTERVAL) {
                return Err("signing key not found and JWKS refresh is rate limited".into());
            }
            refresh.insert(url.to_owned(), now);
        }
        let set = self
            .fetcher
            .fetch_jwks(url)
            .await
            .map_err(|_| "JWKS document could not be fetched".to_owned())?;
        let key = find_jwk_key(&set, kid, alg_name)?;
        self.jwks_cache.write().await.insert(
            url.to_owned(),
            CachedJwks {
                fetched_at: Instant::now(),
                set,
            },
        );
        Ok(key)
    }

    async fn cached_key(
        &self,
        url: &str,
        kid: &str,
        alg_name: &str,
    ) -> Result<Option<DecodingKey>, String> {
        let cache = self.jwks_cache.read().await;
        let Some(entry) = cache.get(url) else {
            return Ok(None);
        };
        if entry.fetched_at.elapsed() > self.config.jwks_cache_ttl {
            return Ok(None);
        }
        match find_jwk_key(&entry.set, kid, alg_name) {
            Ok(key) => Ok(Some(key)),
            Err(_) => Ok(None),
        }
    }
}

fn find_jwk_key(set: &JwkSet, kid: &str, alg_name: &str) -> Result<DecodingKey, String> {
    let jwk = set
        .find(kid)
        .ok_or_else(|| "signing key kid was not found".to_owned())?;
    validate_public_jwk(jwk, alg_name)?;
    DecodingKey::from_jwk(jwk).map_err(|_| "signing key is unusable".to_owned())
}

fn validate_public_jwk(jwk: &Jwk, alg_name: &str) -> Result<(), String> {
    let value = serde_json::to_value(jwk).map_err(|_| "signing key is invalid".to_owned())?;
    if value.get("d").is_some()
        || value.get("p").is_some()
        || value.get("q").is_some()
        || value.get("k").is_some()
    {
        return Err("signing key must contain only public parameters".into());
    }
    if value
        .get("alg")
        .and_then(Value::as_str)
        .is_some_and(|alg| alg != alg_name)
    {
        return Err("signing key algorithm does not match assertion".into());
    }
    Ok(())
}

fn algorithm_name(algorithm: Algorithm) -> &'static str {
    match algorithm {
        Algorithm::HS256 => "HS256",
        Algorithm::HS384 => "HS384",
        Algorithm::HS512 => "HS512",
        Algorithm::ES256 => "ES256",
        Algorithm::ES384 => "ES384",
        Algorithm::RS256 => "RS256",
        Algorithm::RS384 => "RS384",
        Algorithm::RS512 => "RS512",
        Algorithm::PS256 => "PS256",
        Algorithm::PS384 => "PS384",
        Algorithm::PS512 => "PS512",
        Algorithm::EdDSA => "EdDSA",
        _ => "unknown",
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
        })
}

#[derive(Debug, Deserialize)]
struct AssertionClaims {
    iss: String,
    sub: String,
    #[allow(dead_code)]
    aud: Value,
    exp: i64,
    #[allow(dead_code)]
    nbf: Option<i64>,
    iat: Option<i64>,
    jti: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AwsStsAssertion {
    authorization: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
}

struct AwsCredentialScope {
    region: String,
}

struct ParsedAwsStsAssertion {
    credential: AwsCredentialScope,
    timestamp: i64,
}

const AWS_STS_ALLOWED_SIGNED_HEADERS: &[&str] = &[
    "content-type",
    "x-amz-content-sha256",
    "x-amz-date",
    "x-amz-security-token",
    "x-amz-user-agent",
];

fn parse_aws_sts_assertion(assertion: &AwsStsAssertion) -> Result<ParsedAwsStsAssertion, String> {
    if assertion.authorization.len() > 4096 || assertion.authorization.chars().any(char::is_control)
    {
        return Err("invalid AWS authorization header".into());
    }
    let rest = assertion
        .authorization
        .strip_prefix("AWS4-HMAC-SHA256 ")
        .ok_or_else(|| "AWS authorization must use AWS4-HMAC-SHA256".to_owned())?;
    let mut credential = None;
    let mut signed_headers = None;
    let mut signature = None;
    for part in rest.split(',') {
        let part = part.trim();
        if let Some(value) = part.strip_prefix("Credential=") {
            if credential.replace(value.to_owned()).is_some() {
                return Err("duplicate AWS credential scope".into());
            }
        } else if let Some(value) = part.strip_prefix("SignedHeaders=") {
            if signed_headers.replace(value.to_owned()).is_some() {
                return Err("duplicate AWS signed headers".into());
            }
        } else if let Some(value) = part.strip_prefix("Signature=") {
            if signature.replace(value.to_owned()).is_some() {
                return Err("duplicate AWS signature".into());
            }
        } else {
            return Err("unknown AWS authorization component".into());
        }
    }
    let credential = credential.ok_or_else(|| "AWS credential scope is missing".to_owned())?;
    let signed_headers =
        signed_headers.ok_or_else(|| "AWS signed headers are missing".to_owned())?;
    let signature = signature.ok_or_else(|| "AWS signature is missing".to_owned())?;
    if signature.len() != 64 || !signature.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err("AWS signature is invalid".into());
    }
    let scope_parts: Vec<&str> = credential.split('/').collect();
    if scope_parts.len() != 5 {
        return Err("AWS credential scope is malformed".into());
    }
    let access_key = scope_parts[0];
    if !(16..=128).contains(&access_key.len())
        || !access_key.chars().all(|ch| ch.is_ascii_alphanumeric())
    {
        return Err("AWS access key id is invalid".into());
    }
    let date = scope_parts[1];
    if date.len() != 8 || !date.chars().all(|ch| ch.is_ascii_digit()) {
        return Err("AWS credential date is invalid".into());
    }
    let region = scope_parts[2];
    if !(2..=32).contains(&region.len())
        || !region
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
        || region.starts_with('-')
        || region.ends_with('-')
    {
        return Err("AWS credential region is invalid".into());
    }
    if scope_parts[3] != "sts" || scope_parts[4] != "aws4_request" {
        return Err("AWS credential scope must target sts/aws4_request".into());
    }
    let signed: Vec<&str> = signed_headers.split(';').collect();
    if signed.is_empty() {
        return Err("AWS signed headers are empty".into());
    }
    let mut seen = BTreeSet::new();
    for header in &signed {
        if header.is_empty()
            || header.len() > 64
            || !header
                .chars()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
            || !seen.insert(*header)
        {
            return Err("AWS signed headers are invalid".into());
        }
    }
    for required in ["host", "x-amz-date", "x-amz-security-token"] {
        if !seen.contains(required) {
            return Err("AWS request must sign host, x-amz-date, and x-amz-security-token".into());
        }
    }
    let mut expected_headers = BTreeSet::new();
    for (name, value) in &assertion.headers {
        if name == "host" || name == "authorization" {
            return Err("AWS assertion must not supply host or authorization headers".into());
        }
        if !AWS_STS_ALLOWED_SIGNED_HEADERS.contains(&name.as_str()) {
            return Err("AWS assertion contains an unsupported header".into());
        }
        if value.is_empty() || value.len() > 8192 || value.chars().any(char::is_control) {
            return Err("AWS assertion header value is invalid".into());
        }
        expected_headers.insert(name.as_str());
    }
    let signed_without_host: BTreeSet<&str> = seen
        .iter()
        .copied()
        .filter(|header| *header != "host")
        .collect();
    if signed_without_host != expected_headers {
        return Err("AWS assertion headers do not match the signed headers".into());
    }
    let amz_date = assertion
        .headers
        .get("x-amz-date")
        .ok_or_else(|| "AWS x-amz-date header is missing".to_owned())?;
    if amz_date.len() != 16 || &amz_date[..8] != date {
        return Err("AWS x-amz-date does not match the credential date".into());
    }
    let parsed_date = chrono::NaiveDateTime::parse_from_str(amz_date, "%Y%m%dT%H%M%SZ")
        .map_err(|_| "AWS x-amz-date is malformed".to_owned())?;
    Ok(ParsedAwsStsAssertion {
        credential: AwsCredentialScope {
            region: region.to_owned(),
        },
        timestamp: parsed_date.and_utc().timestamp(),
    })
}

struct StsCallerIdentity {
    arn: String,
    account: String,
}

fn parse_sts_identity(body: &[u8]) -> Result<StsCallerIdentity, String> {
    let text =
        std::str::from_utf8(body).map_err(|_| "AWS STS response is not valid XML".to_owned())?;
    let mut reader = quick_xml::Reader::from_str(text);
    reader.config_mut().trim_text(true);
    let mut stack: Vec<String> = Vec::new();
    let mut arn = String::new();
    let mut account = String::new();
    let mut saw_result = false;
    loop {
        match reader
            .read_event()
            .map_err(|_| "AWS STS response is not valid XML".to_owned())?
        {
            quick_xml::events::Event::Start(element) => {
                let name = element.local_name().as_ref().to_owned();
                if name == "GetCallerIdentityResult" {
                    saw_result = true;
                }
                stack.push(name);
            }
            quick_xml::events::Event::Text(text) => {
                if stack.len() >= 2 && stack[stack.len() - 2] == "GetCallerIdentityResult" {
                    match stack.last().map(String::as_str) {
                        Some("Arn") => arn.push_str(&text.xml10_content()),
                        Some("Account") => account.push_str(&text.xml10_content()),
                        _ => {}
                    }
                }
            }
            quick_xml::events::Event::End(_) => {
                stack.pop();
            }
            quick_xml::events::Event::Eof => break,
            _ => {}
        }
    }
    if !saw_result || arn.is_empty() || account.is_empty() {
        return Err("AWS STS response did not include caller identity".into());
    }
    Ok(StsCallerIdentity { arn, account })
}

fn parse_basic_auth(headers: &HeaderMap) -> Result<Option<(String, String)>, TokenFailure> {
    let Some(value) = headers.get(AUTHORIZATION) else {
        return Ok(None);
    };
    let value = value
        .to_str()
        .map_err(|_| TokenFailure::invalid_request("invalid Authorization header"))?;
    let Some((scheme, encoded)) = value.split_once(' ') else {
        return Err(TokenFailure::invalid_client(
            "unsupported client authentication method",
            false,
        ));
    };
    if !scheme.eq_ignore_ascii_case("basic") {
        return Err(TokenFailure::invalid_client(
            "unsupported client authentication method",
            false,
        ));
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .map_err(|_| TokenFailure::invalid_client("invalid Basic credential", true))?;
    let decoded = String::from_utf8(decoded)
        .map_err(|_| TokenFailure::invalid_client("invalid Basic credential", true))?;
    let (client_id, secret) = decoded
        .split_once(':')
        .ok_or_else(|| TokenFailure::invalid_client("invalid Basic credential", true))?;
    Ok(Some((client_id.to_owned(), secret.to_owned())))
}

/// Parses an `application/x-www-form-urlencoded` token endpoint body.
fn parse_token_form(body: &Bytes) -> HashMap<String, String> {
    let mut form = HashMap::new();
    for (key, value) in url::form_urlencoded::parse(body) {
        form.insert(key.into_owned(), value.into_owned());
    }
    form
}

fn oauth_failure_key(source: &str, client_id: Option<&str>) -> String {
    let client = client_id
        .map(|id| format!("{:?}", hash_credential(id)))
        .unwrap_or_else(|| "missing".into());
    format!("oauth:{source}:{client}")
}

fn oauth_source_key(source: &str) -> String {
    format!("oauth-source:{source}")
}

/// `GET /.well-known/oauth-authorization-server` (RFC 8414).
#[utoipa::path(
    get,
    path = "/.well-known/oauth-authorization-server",
    operation_id = "oauthAuthorizationServerMetadata",
    tag = "oauth",
    summary = "Fetch OAuth authorization server metadata",
    responses((status = 200, description = "Successful response", body = OAuthAuthorizationServerMetadata))
)]
pub(crate) async fn authorization_server_metadata(
    State(state): State<AppState>,
) -> Json<OAuthAuthorizationServerMetadata> {
    Json(state.auth.oauth_service().metadata())
}

/// `GET /oauth/authorize` refuses browser redirect authorization flows.
#[utoipa::path(
    get,
    path = "/oauth/authorize",
    operation_id = "oauthAuthorize",
    tag = "oauth",
    summary = "Browser redirect authorization is not supported",
    responses(
        (status = 400, description = "Browser redirect flows are refused with unsupported_response_type")
    )
)]
pub(crate) async fn authorize() -> Response {
    let mut response = (
        StatusCode::BAD_REQUEST,
        Json(OAuthErrorResponse {
            error: "unsupported_response_type",
            error_description: Some(
                "browser redirect authorization flows are not supported; use grant_type=client_credentials"
                    .into(),
            ),
        }),
    )
        .into_response();
    no_store(&mut response);
    response
}

/// `POST /oauth/token` with `grant_type=client_credentials`.
#[utoipa::path(
    post,
    path = "/oauth/token",
    operation_id = "oauthToken",
    tag = "oauth",
    summary = "Exchange client credentials for an access token",
    request_body(content = inline(OAuthTokenRequest), content_type = "application/x-www-form-urlencoded"),
    responses(
        (status = 200, description = "Successful token response", body = OAuthTokenResponse),
        (status = 400, description = "Invalid request, scope, or grant type"),
        (status = 401, description = "Invalid client authentication"),
        (status = 429, description = "Failed attempts rate limited")
    )
)]
pub(crate) async fn token(State(state): State<AppState>, request: Request) -> Response {
    let source = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(address)| address.ip().to_string())
        .unwrap_or_else(|| "unknown".into());
    let headers = request.headers().clone();
    let body = match to_bytes(request.into_body(), 64 * 1024).await {
        Ok(body) => body,
        Err(_) => {
            return TokenFailure::invalid_request("token request body is too large")
                .into_response();
        }
    };
    let form = parse_token_form(&body);
    let service = state.auth.oauth_service();
    match service.exchange(&headers, &form).await {
        Ok(token) => {
            let mut response = (StatusCode::OK, Json(token)).into_response();
            no_store(&mut response);
            response
        }
        Err(failure) => {
            let client_id = form
                .get("client_id")
                .cloned()
                .or_else(|| parse_basic_auth(&headers).ok().flatten().map(|(id, _)| id));
            if failure.is_auth_failure() {
                let source_key = oauth_source_key(&source);
                let client_key = oauth_failure_key(&source, client_id.as_deref());
                let _ = state.store.record_auth_failure(&source_key).await;
                let _ = state.store.record_auth_failure(&client_key).await;
                let limited = state
                    .store
                    .auth_failure_limited(&source_key, FAILED_ATTEMPT_LIMIT)
                    .await
                    .unwrap_or(false)
                    || state
                        .store
                        .auth_failure_limited(&client_key, FAILED_ATTEMPT_LIMIT)
                        .await
                        .unwrap_or(false);
                if limited {
                    return TokenFailure::temporarily_unavailable().into_response();
                }
            }
            failure.into_response()
        }
    }
}

/// Validates a configured key URL's syntax and literal host before storing it.
pub(crate) fn validate_configured_key_url(url: &str) -> Result<(), String> {
    let parsed = validate_key_url(url)?;
    match parsed.host() {
        Some(url::Host::Ipv4(ip)) if ipv4_forbidden(ip) => {
            Err("key URL must not point to an internal address".into())
        }
        Some(url::Host::Ipv6(ip)) if ipv6_forbidden(ip) => {
            Err("key URL must not point to an internal address".into())
        }
        Some(url::Host::Domain(domain)) => {
            let lower = domain.to_ascii_lowercase();
            if lower == "localhost"
                || lower.ends_with(".localhost")
                || lower.ends_with(".local")
                || lower.ends_with(".internal")
            {
                Err("key URL must not point to an internal host".into())
            } else {
                Ok(())
            }
        }
        Some(url::Host::Ipv4(_) | url::Host::Ipv6(_)) => Ok(()),
        None => Err("key URL must include a host".into()),
    }
}

/// Validates a public JWK input from admin configuration.
pub(crate) fn validate_jwk_input(kid: &str, alg: &str, jwk: &Value) -> Result<Jwk, String> {
    if kid.is_empty() || kid.len() > 256 {
        return Err("signing key kid must contain 1 to 256 characters".into());
    }
    if !validate_oauth_algorithm(alg) {
        return Err(format!("unsupported signing algorithm: {alg}"));
    }
    if jwk.get("d").is_some()
        || jwk.get("p").is_some()
        || jwk.get("q").is_some()
        || jwk.get("k").is_some()
    {
        return Err("signing key must contain only public parameters".into());
    }
    let parsed: Jwk =
        serde_json::from_value(jwk.clone()).map_err(|_| "invalid public JWK".to_owned())?;
    validate_public_jwk(&parsed, alg)?;
    DecodingKey::from_jwk(&parsed).map_err(|_| "public JWK is unusable".to_owned())?;
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn internal_and_non_https_key_urls_are_rejected() {
        for url in [
            "http://example.com/jwks",
            "https://user:pass@example.com/jwks",
            "https://example.com:8443/jwks",
            "file:///etc/passwd",
        ] {
            assert!(validate_key_url(url).is_err(), "accepted {url}");
        }
        for url in [
            "https://127.0.0.1/jwks",
            "https://localhost/jwks",
            "https://10.0.0.1/jwks",
            "https://169.254.169.254/latest/meta-data",
            "https://[::1]/jwks",
            "https://metadata.internal/jwks",
        ] {
            assert!(validate_configured_key_url(url).is_err(), "accepted {url}");
        }
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "192.168.1.1",
            "172.16.0.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fc00::1",
            "fe80::1",
        ] {
            assert!(
                ip_forbidden(ip.parse().unwrap()),
                "public check accepted {ip}"
            );
        }
        assert!(!ip_forbidden("93.184.216.34".parse().unwrap()));
    }

    #[tokio::test]
    async fn safe_fetcher_blocks_internal_addresses_and_bad_schemes() {
        let fetcher = SafeJwksFetcher::new();
        for url in [
            "http://127.0.0.1/jwks",
            "https://127.0.0.1/jwks",
            "https://10.0.0.1/jwks",
            "https://[::1]/jwks",
            "https://localhost/jwks",
        ] {
            assert!(fetcher.fetch_jwks(url).await.is_err(), "accepted {url}");
        }
    }

    #[tokio::test]
    async fn safe_fetcher_blocks_redirects_oversize_and_timeout_in_test_loopback_mode() {
        let fetcher = SafeJwksFetcher {
            timeout: Duration::from_millis(100),
            max_bytes: 32,
            allow_loopback_test: true,
        };

        let redirect = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(302).insert_header("location", "https://example.com/jwks"),
            )
            .mount(&redirect)
            .await;
        let error = fetcher
            .fetch_jwks(&format!(
                "http://{}/jwks",
                redirect.uri().trim_start_matches("http://")
            ))
            .await
            .unwrap_err();
        assert!(error.contains("redirect"), "{error}");

        let large = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{\"keys\":[]}".repeat(100)))
            .mount(&large)
            .await;
        let error = fetcher
            .fetch_jwks(&format!(
                "http://{}/jwks",
                large.uri().trim_start_matches("http://")
            ))
            .await
            .unwrap_err();
        assert!(error.contains("too large"), "{error}");

        let slow = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(300)))
            .mount(&slow)
            .await;
        assert!(
            fetcher
                .fetch_jwks(&format!(
                    "http://{}/jwks",
                    slow.uri().trim_start_matches("http://")
                ))
                .await
                .is_err()
        );

        let ok = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"keys": []})))
            .mount(&ok)
            .await;
        let set = fetcher
            .fetch_jwks(&format!(
                "http://{}/jwks",
                ok.uri().trim_start_matches("http://")
            ))
            .await
            .unwrap();
        assert!(set.keys.is_empty());
    }

    #[tokio::test]
    async fn safe_metadata_fetcher_blocks_internal_addresses_redirects_oversize_and_timeout() {
        let fetcher = SafeClientMetadataFetcher::new();
        for url in [
            "http://127.0.0.1/metadata.json",
            "https://127.0.0.1/metadata.json",
            "https://10.0.0.1/metadata.json",
            "https://[::1]/metadata.json",
            "https://169.254.169.254/latest/meta-data",
            "https://localhost/metadata.json",
        ] {
            assert!(fetcher.fetch_metadata(url).await.is_err(), "accepted {url}");
        }

        let loopback = SafeClientMetadataFetcher {
            timeout: Duration::from_millis(100),
            max_bytes: 64,
            allow_loopback_test: true,
        };
        let redirect = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(302).insert_header("location", "https://example.com/md"),
            )
            .mount(&redirect)
            .await;
        let error = loopback
            .fetch_metadata(&format!(
                "http://{}/metadata.json",
                redirect.uri().trim_start_matches("http://")
            ))
            .await
            .unwrap_err();
        assert!(error.contains("redirect"), "{error}");

        let large = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("{\"pad\":\"".to_owned() + &"x".repeat(200) + "\"}"),
            )
            .mount(&large)
            .await;
        let error = loopback
            .fetch_metadata(&format!(
                "http://{}/metadata.json",
                large.uri().trim_start_matches("http://")
            ))
            .await
            .unwrap_err();
        assert!(error.contains("too large"), "{error}");

        let slow = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(300))
                    .set_body_json(json!({"client_name": "slow"})),
            )
            .mount(&slow)
            .await;
        assert!(
            loopback
                .fetch_metadata(&format!(
                    "http://{}/metadata.json",
                    slow.uri().trim_start_matches("http://")
                ))
                .await
                .is_err()
        );

        let ok = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"client_name": "ok"})))
            .mount(&ok)
            .await;
        let document = loopback
            .fetch_metadata(&format!(
                "http://{}/metadata.json",
                ok.uri().trim_start_matches("http://")
            ))
            .await
            .unwrap();
        assert_eq!(document["client_name"], "ok");
    }
}
