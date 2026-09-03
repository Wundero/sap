//! WebSocket token validation for live-session streams.

use sap_auth::token::{AccessToken, validate_access_token};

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
    /// No matching session exists for the token.
    #[error("session not found for token")]
    SessionNotFound,
}

/// Validate a WebSocket access token and return the authenticated session ID.
///
/// The token is verified via `sap-auth`, then the session must exist in Redis
/// with state [`SessionState::Open`].
///
/// # Errors
///
/// Returns [`WsAuthError::InvalidToken`] for bad tokens or non-open sessions,
/// and [`WsAuthError::SessionNotFound`] when the session is missing.
pub async fn validate_ws_token(
    token_str: &str,
    sessions: &SessionStore,
) -> Result<SessionId, WsAuthError> {
    let token = AccessToken(token_str.to_string());
    let session_id = validate_access_token(&token).map_err(|_| WsAuthError::InvalidToken)?;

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
    use sap_auth::middleware::extract_token_from_query;
    use sap_auth::token::mint_tokens;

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

    #[test]
    fn extract_token_present() {
        let token = extract_token_from_query("access_token=abc123&other=val");
        assert_eq!(token.unwrap().0, "abc123");
    }

    #[test]
    fn extract_token_absent() {
        assert!(extract_token_from_query("foo=bar").is_none());
    }

    #[tokio::test]
    async fn validate_ws_token_valid() {
        set_auth_secret();
        let sid = SessionId::new();
        let (access, _) = mint_tokens(&sid).unwrap();
        let store = get_store().await;
        let record = SessionRecord {
            session_id: sid,
            state: SessionState::Open,
            created_at: Utc::now(),
            access_token_hash: "hash".to_string(),
            config: SessionConfig {
                rolling_correction: RollingCorrectionConfig::default(),
                progressive_offline_quality: false,
            },
        };
        store.store_session(&record).await.unwrap();
        let validated = validate_ws_token(&access.0, &store).await.unwrap();
        assert_eq!(validated, sid);
        del(sid).await;
    }

    #[tokio::test]
    async fn validate_ws_token_invalid() {
        set_auth_secret();
        let store = get_store().await;
        let result = validate_ws_token("not-a-valid-token", &store).await;
        assert!(matches!(result, Err(WsAuthError::InvalidToken)));
    }

    #[tokio::test]
    async fn validate_ws_token_session_not_found() {
        set_auth_secret();
        let sid = SessionId::new();
        let (access, _) = mint_tokens(&sid).unwrap();
        let store = get_store().await;
        // token is valid but no matching session is stored
        let result = validate_ws_token(&access.0, &store).await;
        assert!(matches!(result, Err(WsAuthError::SessionNotFound)));
    }
}
