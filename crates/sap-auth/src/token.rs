//! HMAC access/refresh token minting, validation, refresh, and revocation.
//!
//! Token formats:
//! - Access token: `sap_at_v1.<base64url_json_payload>.<base64url_hmac_signature>`.
//!   The HMAC-SHA256 is computed over everything before the final `.` and
//!   verified in constant time via [`hmac::Mac::verify_slice`].
//! - Refresh token: `sap_rt_v1.<32_byte_hex_random>`, an opaque random string
//!   stored in Redis under `refresh_token:{hex}` with a TTL.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use redis::aio::ConnectionManager;
use sap_live_core::types::SessionId;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::config::{AuthConfig, MIN_SIGNING_KEY_LENGTH};
use crate::error::AuthError;

type HmacSha256 = Hmac<Sha256>;

const ACCESS_PREFIX: &str = "sap_at_v1.";
const REFRESH_PREFIX: &str = "sap_rt_v1.";

/// Access token wrapper. Format: `sap_at_v1.<base64url_payload>.<base64url_sig>`.
#[derive(Clone, PartialEq, Eq)]
pub struct AccessToken(String);

/// Refresh token wrapper. Format: `sap_rt_v1.<32_byte_hex_random>`.
#[derive(Clone, PartialEq, Eq)]
pub struct RefreshToken(String);

impl AccessToken {
    /// Borrow the raw token string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consume the wrapper, returning the raw token string.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl RefreshToken {
    /// Borrow the raw token string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consume the wrapper, returning the raw token string.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl std::fmt::Display for AccessToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::fmt::Display for RefreshToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

// Tokens are secrets: never leak them through Debug output.
impl std::fmt::Debug for AccessToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("AccessToken").field(&"<redacted>").finish()
    }
}

impl std::fmt::Debug for RefreshToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("RefreshToken").field(&"<redacted>").finish()
    }
}

/// Signed access token payload (not encrypted).
#[derive(Debug, Serialize, Deserialize)]
struct TokenPayload {
    session_id: String,
    exp: u64,
    iat: u64,
}

/// Refresh token record stored in Redis.
#[derive(Debug, Serialize, Deserialize)]
struct RefreshTokenEntry {
    session_id: String,
    exp: u64,
}

/// Mint an access + refresh token pair for a session.
///
/// The refresh token is persisted to Redis under `refresh_token:{hex}` with
/// `EX = config.refresh_token_ttl`; the access token is stateless (HMAC).
///
/// # Errors
///
/// Returns an [`AuthError`] if signing, randomness, serialization, or the
/// Redis write fails.
pub async fn mint_tokens(
    session_id: &SessionId,
    config: &AuthConfig,
    redis: &mut ConnectionManager,
) -> Result<(AccessToken, RefreshToken), AuthError> {
    let access = mint_access_token(session_id, config)?;
    let refresh = generate_refresh_token()?;

    let entry = RefreshTokenEntry {
        session_id: session_id.to_string(),
        exp: unix_now()? + config.refresh_token_ttl,
    };
    let value = serde_json::to_string(&entry)?;
    let key = refresh_token_key(refresh_hex(&refresh.0)?);

    redis::cmd("SET")
        .arg(&key)
        .arg(&value)
        .arg("EX")
        .arg(config.refresh_token_ttl)
        .query_async::<_, ()>(redis)
        .await?;

    Ok((access, refresh))
}

/// Mint a stateless access token only (no Redis access).
///
/// # Errors
///
/// Returns an [`AuthError`] if signing or serialization fails.
pub fn mint_access_token(
    session_id: &SessionId,
    config: &AuthConfig,
) -> Result<AccessToken, AuthError> {
    let now = unix_now()?;
    let payload = TokenPayload {
        session_id: session_id.to_string(),
        exp: now + config.access_token_ttl,
        iat: now,
    };
    let payload_json = serde_json::to_string(&payload)?;
    let payload_b64 = URL_SAFE_NO_PAD.encode(payload_json.as_bytes());

    let prefix = format!("{ACCESS_PREFIX}{payload_b64}");
    let sig = sign(&prefix, config)?;

    Ok(AccessToken(format!("{prefix}.{sig}")))
}

/// Validate an access token and return its session ID.
///
/// # Errors
///
/// Returns [`AuthError::InvalidTokenFormat`], [`AuthError::InvalidSignature`],
/// or [`AuthError::TokenExpired`] for malformed, forged, or stale tokens.
pub fn validate_access_token(token: &str, config: &AuthConfig) -> Result<SessionId, AuthError> {
    let payload = verify_and_extract(token, config)?;
    parse_session_id(&payload.session_id)
}

/// Return the expiry instant of a valid access token.
///
/// # Errors
///
/// Returns the same errors as [`validate_access_token`].
pub fn access_token_expires_at(
    token: &str,
    config: &AuthConfig,
) -> Result<DateTime<Utc>, AuthError> {
    let payload = verify_and_extract(token, config)?;
    DateTime::from_timestamp(payload.exp as i64, 0).ok_or(AuthError::InvalidTokenFormat)
}

/// Validate a refresh token against Redis and return its session ID.
///
/// # Errors
///
/// Returns [`AuthError::InvalidTokenFormat`], [`AuthError::RefreshTokenNotFound`],
/// or [`AuthError::RefreshTokenExpired`].
pub async fn validate_refresh_token(
    refresh_token: &str,
    redis: &mut ConnectionManager,
) -> Result<SessionId, AuthError> {
    let hex = refresh_hex(refresh_token)?;
    let key = refresh_token_key(hex);

    let value: Option<String> = redis::cmd("GET").arg(&key).query_async(redis).await?;
    let value = value.ok_or(AuthError::RefreshTokenNotFound)?;

    let entry: RefreshTokenEntry = serde_json::from_str(&value)?;
    if entry.exp <= unix_now()? {
        return Err(AuthError::RefreshTokenExpired);
    }

    parse_session_id(&entry.session_id)
}

/// Mint a fresh access token from a valid refresh token.
///
/// Non-rotating for MVP: the same refresh token remains valid until its TTL
/// expires. Token rotation is planned post-MVP.
///
/// # Errors
///
/// Returns the same errors as [`validate_refresh_token`] plus any error from
/// [`mint_access_token`].
pub async fn refresh_access_token(
    refresh_token: &str,
    config: &AuthConfig,
    redis: &mut ConnectionManager,
) -> Result<AccessToken, AuthError> {
    let session_id = validate_refresh_token(refresh_token, redis).await?;
    mint_access_token(&session_id, config)
}

/// Revoke a session's refresh token by deleting its Redis key.
///
/// Access tokens are stateless (HMAC), so they remain valid until their own
/// short expiry — an accepted tradeoff for MVP.
///
/// # Errors
///
/// Returns an [`AuthError`] if the Redis delete fails.
pub async fn revoke_session_tokens(
    refresh_token: &str,
    redis: &mut ConnectionManager,
) -> Result<(), AuthError> {
    let hex = refresh_hex(refresh_token)?;
    let key = refresh_token_key(hex);
    redis::cmd("DEL")
        .arg(&key)
        .query_async::<_, ()>(redis)
        .await?;
    Ok(())
}

/// Verify a token and return its decoded payload.
fn verify_and_extract(token: &str, config: &AuthConfig) -> Result<TokenPayload, AuthError> {
    let rest = token
        .strip_prefix(ACCESS_PREFIX)
        .ok_or(AuthError::InvalidTokenFormat)?;
    let (payload_b64, sig_b64) = rest.rsplit_once('.').ok_or(AuthError::InvalidTokenFormat)?;
    if payload_b64.is_empty() || sig_b64.is_empty() {
        return Err(AuthError::InvalidTokenFormat);
    }

    let sig = URL_SAFE_NO_PAD
        .decode(sig_b64)
        .map_err(|_| AuthError::InvalidTokenFormat)?;

    let prefix = format!("{ACCESS_PREFIX}{payload_b64}");
    verify_signature(&prefix, &sig, config)?;

    let payload_json = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .map_err(|_| AuthError::InvalidTokenFormat)?;
    let payload: TokenPayload = serde_json::from_slice(&payload_json)?;

    if payload.exp <= unix_now()? {
        return Err(AuthError::TokenExpired {
            expired_at: DateTime::from_timestamp(payload.exp as i64, 0)
                .ok_or(AuthError::InvalidTokenFormat)?,
        });
    }

    Ok(payload)
}

/// Compute the base64url HMAC signature for `prefix`.
fn sign(prefix: &str, config: &AuthConfig) -> Result<String, AuthError> {
    let mut mac =
        HmacSha256::new_from_slice(&config.signing_key).map_err(|_| AuthError::KeyTooShort {
            actual: config.signing_key.len(),
            minimum: MIN_SIGNING_KEY_LENGTH,
        })?;
    mac.update(prefix.as_bytes());
    Ok(URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()))
}

/// Verify `sig` against the HMAC of `prefix` (constant time).
fn verify_signature(prefix: &str, sig: &[u8], config: &AuthConfig) -> Result<(), AuthError> {
    let mut mac =
        HmacSha256::new_from_slice(&config.signing_key).map_err(|_| AuthError::KeyTooShort {
            actual: config.signing_key.len(),
            minimum: MIN_SIGNING_KEY_LENGTH,
        })?;
    mac.update(prefix.as_bytes());
    mac.verify_slice(sig)
        .map_err(|_| AuthError::InvalidSignature)
}

/// Generate an opaque 32-byte random refresh token.
fn generate_refresh_token() -> Result<RefreshToken, AuthError> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes)
        .map_err(|e| AuthError::Serialization(format!("OS RNG failure: {e}")))?;
    Ok(RefreshToken(format!(
        "{REFRESH_PREFIX}{}",
        hex_encode(&bytes)
    )))
}

/// Strip the `sap_rt_v1.` prefix, returning the hex body.
fn refresh_hex(token: &str) -> Result<&str, AuthError> {
    token
        .strip_prefix(REFRESH_PREFIX)
        .ok_or(AuthError::InvalidTokenFormat)
}

/// Redis key for a refresh token's hex body.
fn refresh_token_key(hex: &str) -> String {
    format!("refresh_token:{hex}")
}

/// Current Unix time in seconds.
fn unix_now() -> Result<u64, AuthError> {
    let ts = Utc::now().timestamp();
    u64::try_from(ts).map_err(|e| AuthError::Serialization(format!("negative timestamp: {e}")))
}

/// Parse a UUID string into a [`SessionId`] without a direct `uuid` dependency.
fn parse_session_id(s: &str) -> Result<SessionId, AuthError> {
    let json = format!("\"{s}\"");
    serde_json::from_str::<SessionId>(&json).map_err(AuthError::from)
}

fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(&mut s, "{b:02x}").expect("write to String is infallible");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config() -> AuthConfig {
        AuthConfig::new(vec![7u8; 32], 7_200, 86_400).unwrap()
    }

    async fn redis_conn() -> ConnectionManager {
        let client = redis::Client::open("redis://127.0.0.1:6379/").unwrap();
        client.get_connection_manager().await.unwrap()
    }

    #[tokio::test]
    async fn mint_tokens_produces_valid_pair() {
        let config = test_config();
        let sid = SessionId::new();
        let mut conn = redis_conn().await;
        let (access, refresh) = mint_tokens(&sid, &config, &mut conn).await.unwrap();
        assert!(access.as_str().starts_with("sap_at_v1."));
        assert!(refresh.as_str().starts_with("sap_rt_v1."));
        assert_eq!(refresh.as_str().split('.').nth(1).unwrap().len(), 64);
        delete_refresh(&mut conn, refresh.as_str()).await;
    }

    #[test]
    fn validate_access_token_roundtrip() {
        let config = test_config();
        let sid = SessionId::new();
        let access = mint_access_token(&sid, &config).unwrap();
        assert_eq!(
            validate_access_token(access.as_str(), &config).unwrap(),
            sid
        );
    }

    #[test]
    fn validate_access_token_expired() {
        // ttl = 0 → exp = now → immediately expired.
        let config = AuthConfig::new(vec![7u8; 32], 0, 86_400).unwrap();
        let sid = SessionId::new();
        let access = mint_access_token(&sid, &config).unwrap();
        let err = validate_access_token(access.as_str(), &config).unwrap_err();
        assert!(matches!(err, AuthError::TokenExpired { .. }));
    }

    #[test]
    fn validate_access_token_invalid_signature() {
        let config = test_config();
        let sid = SessionId::new();
        let access = mint_access_token(&sid, &config).unwrap();
        // Flip the first signature byte's top data bit (decodes cleanly but
        // produces a different signature than the payload was signed with).
        let mut bytes = access.into_string().into_bytes();
        let dot = bytes.iter().rposition(|&b| b == b'.').unwrap();
        let idx = dot + 1;
        bytes[idx] = if bytes[idx] == b'A' { b'B' } else { b'A' };
        let raw = String::from_utf8(bytes).unwrap();
        assert!(matches!(
            validate_access_token(&raw, &config).unwrap_err(),
            AuthError::InvalidSignature
        ));
    }

    #[test]
    fn validate_access_token_missing_prefix() {
        let config = test_config();
        assert!(matches!(
            validate_access_token("not-a-valid-token", &config).unwrap_err(),
            AuthError::InvalidTokenFormat
        ));
    }

    #[test]
    fn validate_access_token_tampered_payload() {
        let config = test_config();
        let sid = SessionId::new();
        let access = mint_access_token(&sid, &config).unwrap();

        // Re-encode the payload with a different session_id, keeping the old sig.
        let rest = access.as_str().strip_prefix(ACCESS_PREFIX).unwrap();
        let (payload_b64, sig_b64) = rest.rsplit_once('.').unwrap();
        let payload_json = URL_SAFE_NO_PAD.decode(payload_b64).unwrap();
        let mut payload: TokenPayload = serde_json::from_slice(&payload_json).unwrap();
        payload.session_id = SessionId::new().to_string();
        let new_payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
        let tampered = format!("{ACCESS_PREFIX}{new_payload_b64}.{sig_b64}");

        assert!(matches!(
            validate_access_token(&tampered, &config).unwrap_err(),
            AuthError::InvalidSignature
        ));
    }

    #[tokio::test]
    async fn refresh_token_valid() {
        let config = test_config();
        let sid = SessionId::new();
        let mut conn = redis_conn().await;
        let (_access, refresh) = mint_tokens(&sid, &config, &mut conn).await.unwrap();

        let new_access = refresh_access_token(refresh.as_str(), &config, &mut conn)
            .await
            .unwrap();
        assert_eq!(
            validate_access_token(new_access.as_str(), &config).unwrap(),
            sid
        );
        delete_refresh(&mut conn, refresh.as_str()).await;
    }

    #[tokio::test]
    async fn refresh_token_not_found() {
        let config = test_config();
        let mut conn = redis_conn().await;
        let bogus = RefreshToken(format!("{REFRESH_PREFIX}{}", hex_encode(&[0u8; 32])));
        let err = refresh_access_token(bogus.as_str(), &config, &mut conn)
            .await
            .unwrap_err();
        assert!(matches!(err, AuthError::RefreshTokenNotFound));
    }

    #[tokio::test]
    async fn revoke_session_tokens_removes_key() {
        let config = test_config();
        let sid = SessionId::new();
        let mut conn = redis_conn().await;
        let (_access, refresh) = mint_tokens(&sid, &config, &mut conn).await.unwrap();

        revoke_session_tokens(refresh.as_str(), &mut conn)
            .await
            .unwrap();
        let err = refresh_access_token(refresh.as_str(), &config, &mut conn)
            .await
            .unwrap_err();
        assert!(matches!(err, AuthError::RefreshTokenNotFound));
    }

    #[test]
    fn debug_redacts_tokens() {
        let config = test_config();
        let sid = SessionId::new();
        let access = mint_access_token(&sid, &config).unwrap();
        let refresh = generate_refresh_token().unwrap();
        let access_dbg = format!("{access:?}");
        let refresh_dbg = format!("{refresh:?}");
        assert!(!access_dbg.contains(access.as_str()));
        assert!(!refresh_dbg.contains(refresh.as_str()));
        assert!(access_dbg.contains("<redacted>"));
        assert!(refresh_dbg.contains("<redacted>"));
    }

    /// Delete a refresh token's Redis key (test cleanup).
    async fn delete_refresh(conn: &mut ConnectionManager, token: &str) {
        if let Ok(hex) = refresh_hex(token) {
            let _: () = redis::cmd("DEL")
                .arg(refresh_token_key(hex))
                .query_async(conn)
                .await
                .unwrap();
        }
    }
}
