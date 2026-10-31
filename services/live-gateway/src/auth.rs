//! WebSocket token validation for live-session streams.

use sap_auth::config::AuthConfig;
use sap_auth::error::AuthError;
use sap_auth::ws_auth::validate_ws_token as validate_ws_token_hmac;

use crate::session::{SessionId, SessionState};
use crate::session_store::SessionStore;

/// Errors that can occur while authenticating a WebSocket connection.
#[derive(Debug, thiserror::Error)]
pub enum WsAuthError {
    /// The `access_token` query parameter is missing.
    #[error("access_token query parameter missing")]
    MissingToken,
    /// The access token is invalid or expired.
    #[error("access_token invalid or expired")]
    InvalidToken,
    /// The token belongs to a different session than the URL path names.
    #[error("access_token session_id does not match path")]
    SessionIdMismatch,
    /// No matching session exists for the token.
    #[error("session not found for token")]
    SessionNotFound,
}

/// Validate a WebSocket access token and return the authenticated session ID.
///
/// The token is verified via `sap-auth` (HMAC + cross-check against
/// `expected_session_id`), then the session must exist in Redis with state
/// [`SessionState::Open`].
///
/// # Errors
///
/// Returns [`WsAuthError::InvalidToken`] for bad tokens or non-open sessions,
/// [`WsAuthError::SessionIdMismatch`] for cross-session tokens, and
/// [`WsAuthError::SessionNotFound`] when the session is missing.
pub async fn validate_ws_token(
    token_str: &str,
    expected_session_id: &SessionId,
    config: &AuthConfig,
    sessions: &SessionStore,
) -> Result<SessionId, WsAuthError> {
    let session_id =
        validate_ws_token_hmac(token_str, expected_session_id, config).map_err(|e| {
            if matches!(e, AuthError::SessionIdMismatch) {
                WsAuthError::SessionIdMismatch
            } else {
                WsAuthError::InvalidToken
            }
        })?;

    let record = match sessions.load_session(&session_id).await {
        Ok(Some(record)) => record,
        Ok(None) => return Err(WsAuthError::SessionNotFound),
        Err(e) => {
            tracing::warn!(%session_id, %e, "failed to load session during WS auth");
            return Err(WsAuthError::SessionNotFound);
        }
    };

    if record.state != SessionState::Open {
        return Err(WsAuthError::InvalidToken);
    }

    Ok(session_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{RollingCorrectionConfig, SessionConfig, SessionRecord};
    use crate::session_store::SessionStore;
    use crate::test_support::set_auth_secret;
    use chrono::Utc;
    use sap_auth::token::mint_access_token;

    async fn get_store() -> SessionStore {
        let client = redis::Client::open("redis://127.0.0.1:6379/").unwrap();
        let conn = client.get_connection_manager().await.unwrap();
        SessionStore::new(conn)
    }

    async fn del(sid: SessionId) {
        let client = redis::Client::open("redis://127.0.0.1:6379/").unwrap();
        let mut conn = client.get_connection_manager().await.unwrap();
        let _: () = redis::cmd("DEL")
            .arg(format!("session:{sid}"))
            .query_async(&mut conn)
            .await
            .unwrap();
    }

    fn test_config() -> AuthConfig {
        AuthConfig::new(vec![7u8; 32], 7_200, 86_400).unwrap()
    }

    async fn seed_open_session(sid: SessionId, store: &SessionStore) {
        let record = SessionRecord {
            session_id: sid,
            state: SessionState::Open,
            created_at: Utc::now(),
            access_token_hash: "hash".to_string(),
            config: SessionConfig {
                rolling_correction: RollingCorrectionConfig::default(),
                progressive_offline_quality: false,
                usage_context: sap_core::usage::UsageContext::default(),
            },
        };
        store.store_session(&record).await.unwrap();
    }

    #[tokio::test]
    async fn validate_ws_token_valid() {
        set_auth_secret();
        let config = test_config();
        let sid = SessionId::new();
        let access = mint_access_token(&sid, &config).unwrap();
        let store = get_store().await;
        seed_open_session(sid, &store).await;

        let validated = validate_ws_token(access.as_str(), &sid, &config, &store)
            .await
            .unwrap();
        assert_eq!(validated, sid);
        del(sid).await;
    }

    #[tokio::test]
    async fn validate_ws_token_invalid() {
        set_auth_secret();
        let config = test_config();
        let sid = SessionId::new();
        let store = get_store().await;
        let result = validate_ws_token("not-a-valid-token", &sid, &config, &store).await;
        assert!(matches!(result, Err(WsAuthError::InvalidToken)));
    }

    #[tokio::test]
    async fn validate_ws_token_session_id_mismatch() {
        set_auth_secret();
        let config = test_config();
        let sid_a = SessionId::new();
        let sid_b = SessionId::new();
        let access = mint_access_token(&sid_a, &config).unwrap();
        let store = get_store().await;
        seed_open_session(sid_a, &store).await;

        let result = validate_ws_token(access.as_str(), &sid_b, &config, &store).await;
        assert!(matches!(result, Err(WsAuthError::SessionIdMismatch)));
        del(sid_a).await;
    }

    #[tokio::test]
    async fn validate_ws_token_session_not_found() {
        set_auth_secret();
        let config = test_config();
        let sid = SessionId::new();
        let access = mint_access_token(&sid, &config).unwrap();
        let store = get_store().await;
        // token is valid but no matching session is stored
        let result = validate_ws_token(access.as_str(), &sid, &config, &store).await;
        assert!(matches!(result, Err(WsAuthError::SessionNotFound)));
    }
}
