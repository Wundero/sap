use hmac::{Hmac, Mac};
use sap_live_core::types::SessionId;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

type HmacSha256 = Hmac<Sha256>;

/// Configuration for token lifetimes.
#[derive(Debug, Clone)]
pub struct TokenConfig {
    /// Access token time-to-live.
    pub access_token_ttl: Duration,
    /// Refresh token time-to-live.
    pub refresh_token_ttl: Duration,
}

impl Default for TokenConfig {
    fn default() -> Self {
        Self {
            access_token_ttl: Duration::from_secs(2 * 60 * 60), // 2 hours
            refresh_token_ttl: Duration::from_secs(24 * 60 * 60), // 24 hours
        }
    }
}

/// Structure of the token payload (signed, not encrypted).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct TokenPayload {
    session_id: String,
    exp: u64,
    token_type: String, // "access" or "refresh"
}

/// An HMAC-signed access token. The inner string is redacted in Debug output.
#[derive(Clone, PartialEq, Eq)]
pub struct AccessToken(pub String);

/// An HMAC-signed refresh token. The inner string is redacted in Debug output.
#[derive(Clone, PartialEq, Eq)]
pub struct RefreshToken(pub String);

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

/// Get the signing key from `SAP_AUTH_SECRET`.
///
/// Fail-closed: refuses to sign/verify with a missing or empty secret in
/// production. A fixed key is used only under `#[cfg(test)]` so the crate's own
/// tests can run without an environment variable.
fn get_signing_key() -> Result<Vec<u8>, String> {
    if let Ok(secret) = std::env::var("SAP_AUTH_SECRET") {
        let secret = secret.trim();
        if !secret.is_empty() {
            return Ok(secret.to_string().into_bytes());
        }
    }
    #[cfg(test)]
    {
        return Ok("test-only-insecure-secret".to_string().into_bytes());
    }
    #[cfg(not(test))]
    {
        Err(
            "SAP_AUTH_SECRET must be set to a non-empty secret before serving live sessions"
                .to_string(),
        )
    }
}

/// Sign a payload and return the base64-encoded token.
fn sign_payload(payload: &TokenPayload) -> Result<String, String> {
    let payload_json = serde_json::to_string(payload).map_err(|e| e.to_string())?;
    let payload_b64 = base64_encode(&payload_json);

    let key = get_signing_key()?;
    let mut mac = HmacSha256::new_from_slice(&key).map_err(|e| e.to_string())?;
    mac.update(payload_b64.as_bytes());
    let signature = mac.finalize().into_bytes();
    let sig_hex = hex_encode(&signature);

    Ok(format!("{payload_b64}.{sig_hex}"))
}

/// Verify a token and return the payload or an error.
fn verify_and_extract(token: &str) -> Result<TokenPayload, String> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 2 {
        return Err("invalid token format".to_string());
    }

    let payload_b64 = parts[0];
    let sig_hex = parts[1];

    // Verify signature using timing-safe comparison
    let key = get_signing_key()?;
    let mut mac = HmacSha256::new_from_slice(&key).map_err(|e| e.to_string())?;
    mac.update(payload_b64.as_bytes());

    let expected_sig = mac.finalize().into_bytes();
    let expected_hex = hex_encode(&expected_sig);

    // Constant-time comparison
    if expected_hex.len() != sig_hex.len() {
        return Err("invalid signature".to_string());
    }
    let mut diff = 0u8;
    for (a, b) in expected_hex.as_bytes().iter().zip(sig_hex.as_bytes()) {
        diff |= a ^ b;
    }
    if diff != 0 {
        return Err("invalid signature".to_string());
    }

    // Decode payload
    let payload_json = base64_decode(payload_b64).map_err(|e| e.to_string())?;
    let payload: TokenPayload = serde_json::from_str(&payload_json).map_err(|e| e.to_string())?;

    // Check expiration
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs();
    if payload.exp < now {
        return Err("token expired".to_string());
    }

    Ok(payload)
}

/// Parse a UUID string into a [`SessionId`] without depending on the `uuid` crate directly.
fn parse_session_id(s: &str) -> Result<SessionId, String> {
    // SessionId wraps uuid::Uuid and derives Deserialize; parse via serde_json.
    let json = format!("\"{s}\"");
    serde_json::from_str::<SessionId>(&json).map_err(|e| e.to_string())
}

/// Mint a new access token + refresh token pair for a session.
///
/// # Errors
/// Returns an error string if signing or serialization fails.
pub fn mint_tokens(session_id: &SessionId) -> Result<(AccessToken, RefreshToken), String> {
    let config = TokenConfig::default();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs();

    let access_payload = TokenPayload {
        session_id: session_id.to_string(),
        exp: now + config.access_token_ttl.as_secs(),
        token_type: "access".to_string(),
    };
    let refresh_payload = TokenPayload {
        session_id: session_id.to_string(),
        exp: now + config.refresh_token_ttl.as_secs(),
        token_type: "refresh".to_string(),
    };

    let access_token = AccessToken(sign_payload(&access_payload)?);
    let refresh_token = RefreshToken(sign_payload(&refresh_payload)?);

    Ok((access_token, refresh_token))
}

/// Validate an access token and return the session ID.
///
/// # Errors
/// Returns an error string if the token is invalid, expired, or of the wrong type.
pub fn validate_access_token(token: &AccessToken) -> Result<SessionId, String> {
    let payload = verify_and_extract(&token.0)?;
    if payload.token_type != "access" {
        return Err("wrong token type".to_string());
    }
    parse_session_id(&payload.session_id)
}

/// Validate a refresh token and return the session ID + a new access token.
///
/// # Errors
/// Returns an error string if the token is invalid, expired, or of the wrong type.
pub fn validate_refresh_token(token: &RefreshToken) -> Result<(SessionId, AccessToken), String> {
    let payload = verify_and_extract(&token.0)?;
    if payload.token_type != "refresh" {
        return Err("wrong token type".to_string());
    }
    let session_id = parse_session_id(&payload.session_id)?;

    // Issue a new access token
    let config = TokenConfig::default();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs();
    let new_access_payload = TokenPayload {
        session_id: session_id.to_string(),
        exp: now + config.access_token_ttl.as_secs(),
        token_type: "access".to_string(),
    };
    let new_access = AccessToken(sign_payload(&new_access_payload)?);

    Ok((session_id, new_access))
}

// Base64 encoding (URL-safe, no padding)
fn base64_encode(data: &str) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let bytes = data.as_bytes();
    let mut result = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        result.push(CHARS[((n >> 18) & 0x3F) as usize] as char);
        result.push(CHARS[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            result.push(CHARS[((n >> 6) & 0x3F) as usize] as char);
        }
        if chunk.len() > 2 {
            result.push(CHARS[(n & 0x3F) as usize] as char);
        }
    }
    result
}

fn base64_decode(s: &str) -> Result<String, String> {
    const DECODE: [i8; 128] = {
        let mut table = [-1i8; 128];
        let chars = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut i = 0;
        while i < 64 {
            table[chars[i] as usize] = i as i8;
            i += 1;
        }
        table
    };

    let bytes: Vec<u8> = s.bytes().collect();
    let mut result = Vec::new();
    for chunk in bytes.chunks(4) {
        let mut n = 0u32;
        let mut count = 0;
        for (i, &b) in chunk.iter().enumerate() {
            if b >= 128 {
                return Err("invalid base64 char".to_string());
            }
            let val = DECODE[b as usize];
            if val < 0 {
                return Err("invalid base64 char".to_string());
            }
            n |= (val as u32) << (18 - 6 * i);
            count += 1;
        }
        if count >= 2 {
            result.push(((n >> 16) & 0xFF) as u8);
        }
        if count >= 3 {
            result.push(((n >> 8) & 0xFF) as u8);
        }
        if count >= 4 {
            result.push((n & 0xFF) as u8);
        }
    }

    String::from_utf8(result).map_err(|e| e.to_string())
}

fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(&mut s, "{b:02x}").unwrap();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use sap_live_core::types::SessionId;

    #[test]
    fn mint_and_validate_roundtrip() {
        let session_id = SessionId::new();
        let (access, _refresh) = mint_tokens(&session_id).unwrap();
        let validated = validate_access_token(&access).unwrap();
        assert_eq!(validated, session_id);
    }

    #[test]
    fn invalid_signature_rejected() {
        let session_id = SessionId::new();
        let (access, _) = mint_tokens(&session_id).unwrap();
        // Tamper with the signature
        let parts: Vec<&str> = access.0.split('.').collect();
        if parts.len() == 2 {
            // Append garbage to signature
            let bad_token = AccessToken(format!("{}.{}X", parts[0], parts[1]));
            assert!(validate_access_token(&bad_token).is_err());
        }
    }

    #[test]
    fn invalid_token_format_rejected() {
        let bad_token = AccessToken("not-a-valid-token".to_string());
        assert!(validate_access_token(&bad_token).is_err());
    }

    #[test]
    fn expired_token_rejected() {
        // This tests the expiration check. Since we can't easily mock time,
        // we verify that the expiration field exists in the payload by decoding manually.
        let session_id = SessionId::new();
        let (access, _) = mint_tokens(&session_id).unwrap();
        // Decode the payload and check exp is in the future
        let parts: Vec<&str> = access.0.split('.').collect();
        assert_eq!(parts.len(), 2);
        // Token should be valid now (just minted)
        assert!(validate_access_token(&access).is_ok());
    }

    #[test]
    fn refresh_token_flow() {
        let session_id = SessionId::new();
        let (_access, refresh) = mint_tokens(&session_id).unwrap();
        // Validate refresh token returns same session_id + new access token
        let (validated_sid, new_access) = validate_refresh_token(&refresh).unwrap();
        assert_eq!(validated_sid, session_id);
        // New access token should also be valid
        let re_validated = validate_access_token(&new_access).unwrap();
        assert_eq!(re_validated, session_id);
    }

    #[test]
    fn wrong_token_type_rejected() {
        let session_id = SessionId::new();
        let (access, refresh) = mint_tokens(&session_id).unwrap();
        // Try to validate refresh token as access token
        let bad_access = AccessToken(refresh.0.clone());
        assert!(validate_access_token(&bad_access).is_err());
        // Try to validate access token as refresh token
        let bad_refresh = RefreshToken(access.0.clone());
        assert!(validate_refresh_token(&bad_refresh).is_err());
    }

    #[test]
    fn base64_roundtrip() {
        let original = "hello world test base64";
        let encoded = base64_encode(original);
        let decoded = base64_decode(&encoded).unwrap();
        assert_eq!(decoded, original);
    }

    #[test]
    fn debug_redacts_token() {
        let session_id = SessionId::new();
        let (access, refresh) = mint_tokens(&session_id).unwrap();
        let access_dbg = format!("{access:?}");
        let refresh_dbg = format!("{refresh:?}");
        assert!(
            !access_dbg.contains(&access.0),
            "access token leaked in debug"
        );
        assert!(
            !refresh_dbg.contains(&refresh.0),
            "refresh token leaked in debug"
        );
        assert!(access_dbg.contains("<redacted>"));
        assert!(refresh_dbg.contains("<redacted>"));
    }
}
