//! Authentication error types.

use chrono::{DateTime, Utc};
use thiserror::Error;

/// Errors produced while minting or validating access/refresh tokens.
#[derive(Debug, Error)]
pub enum AuthError {
    /// The request carried no `Authorization` header (or no `access_token` query param).
    #[error("missing token")]
    MissingToken,

    /// The token is not shaped like `sap_at_v1.<payload>.<sig>` / `sap_rt_v1.<hex>`.
    #[error("invalid token format")]
    InvalidTokenFormat,

    /// The HMAC signature does not match the payload.
    #[error("invalid signature")]
    InvalidSignature,

    /// The token's `exp` timestamp is in the past.
    #[error("token expired at {expired_at}")]
    TokenExpired { expired_at: DateTime<Utc> },

    /// The refresh token is absent from Redis (never minted or already revoked).
    #[error("refresh token not found")]
    RefreshTokenNotFound,

    /// The refresh token exists but its stored expiry has passed.
    #[error("refresh token expired")]
    RefreshTokenExpired,

    /// The token's `session_id` does not match the session in the request path.
    #[error("session id mismatch")]
    SessionIdMismatch,

    /// The configured signing key is shorter than the minimum length.
    #[error("signing key too short: {actual} bytes (minimum {minimum})")]
    KeyTooShort { actual: usize, minimum: usize },

    /// No signing secret was configured via `SAP_AUTH_SECRET` / `SAP_AUTH_SECRET_FILE`.
    #[error("SAP_AUTH_SECRET (or SAP_AUTH_SECRET_FILE) must be set")]
    MissingSecret,

    /// The secret file could not be read.
    #[error("failed to read secret file: {0}")]
    SecretFileRead(String),

    /// A Redis operation failed.
    #[error("redis error: {0}")]
    Redis(String),

    /// JSON serialization/deserialization failed.
    #[error("serialization error: {0}")]
    Serialization(String),
}

impl From<serde_json::Error> for AuthError {
    fn from(e: serde_json::Error) -> Self {
        Self::Serialization(e.to_string())
    }
}

impl From<redis::RedisError> for AuthError {
    fn from(e: redis::RedisError) -> Self {
        Self::Redis(e.to_string())
    }
}
