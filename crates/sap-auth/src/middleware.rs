use async_trait::async_trait;
use axum::{
    extract::FromRequestParts,
    http::{StatusCode, header, request::Parts},
};
use sap_live_core::types::SessionId;

use crate::token::{AccessToken, validate_access_token};

/// Extractor that validates the Bearer token from the Authorization header.
///
/// Usage in an axum handler:
/// ```ignore
/// async fn handler(AuthenticatedSession(sid): AuthenticatedSession) { ... }
/// ```
pub struct AuthenticatedSession(pub SessionId);

#[async_trait]
impl<S> FromRequestParts<S> for AuthenticatedSession
where
    S: Send + Sync,
{
    type Rejection = (StatusCode, String);

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let auth_header = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .ok_or((
                StatusCode::UNAUTHORIZED,
                "missing authorization header".to_string(),
            ))?;

        let token_str = auth_header.strip_prefix("Bearer ").ok_or((
            StatusCode::UNAUTHORIZED,
            "invalid authorization format".to_string(),
        ))?;

        let token = AccessToken(token_str.to_string());
        let session_id = validate_access_token(&token)
            .map_err(|e| (StatusCode::UNAUTHORIZED, format!("invalid token: {e}")))?;

        Ok(AuthenticatedSession(session_id))
    }
}

/// Extract an access token from a WebSocket upgrade request query parameter.
///
/// Usage: `ws://host/ws?access_token=...`
#[must_use]
pub fn extract_token_from_query(query: &str) -> Option<AccessToken> {
    for pair in query.split('&') {
        let mut parts = pair.splitn(2, '=');
        if let (Some(key), Some(value)) = (parts.next(), parts.next())
            && key == "access_token"
        {
            return Some(AccessToken(value.to_string()));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_token_from_query_present() {
        let token = extract_token_from_query("access_token=abc123&other=val");
        assert_eq!(token.unwrap().0, "abc123");
    }

    #[test]
    fn extract_token_from_query_absent() {
        assert!(extract_token_from_query("foo=bar").is_none());
    }

    #[test]
    fn extract_token_from_query_empty() {
        assert!(extract_token_from_query("").is_none());
    }
}
