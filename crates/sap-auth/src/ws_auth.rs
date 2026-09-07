//! WebSocket upgrade authentication helpers.

use sap_live_core::types::SessionId;

use crate::config::AuthConfig;
use crate::error::AuthError;
use crate::token::validate_access_token;

/// Validate an access token for a WebSocket connection.
///
/// Performs the same HMAC validation as [`validate_access_token`], then
/// cross-checks that the token's `session_id` matches the session named in the
/// WebSocket URL path.
///
/// # Errors
///
/// Returns [`AuthError::SessionIdMismatch`] when the token is valid but belongs
/// to a different session, and the same errors as [`validate_access_token`]
/// otherwise.
pub fn validate_ws_token(
    token: &str,
    expected_session_id: &SessionId,
    config: &AuthConfig,
) -> Result<SessionId, AuthError> {
    let session_id = validate_access_token(token, config)?;
    if session_id != *expected_session_id {
        return Err(AuthError::SessionIdMismatch);
    }
    Ok(session_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token::mint_access_token;

    fn test_config() -> AuthConfig {
        AuthConfig::new(vec![7u8; 32], 7_200, 86_400).unwrap()
    }

    #[test]
    fn matching_session_id_accepted() {
        let config = test_config();
        let sid = SessionId::new();
        let access = mint_access_token(&sid, &config).unwrap();
        assert_eq!(
            validate_ws_token(access.as_str(), &sid, &config).unwrap(),
            sid
        );
    }

    #[test]
    fn mismatched_session_id_rejected() {
        let config = test_config();
        let sid_a = SessionId::new();
        let sid_b = SessionId::new();
        let access = mint_access_token(&sid_a, &config).unwrap();
        assert!(matches!(
            validate_ws_token(access.as_str(), &sid_b, &config).unwrap_err(),
            AuthError::SessionIdMismatch
        ));
    }

    #[test]
    fn invalid_token_rejected() {
        let config = test_config();
        let sid = SessionId::new();
        assert!(matches!(
            validate_ws_token("bogus", &sid, &config).unwrap_err(),
            AuthError::InvalidTokenFormat
        ));
    }
}
