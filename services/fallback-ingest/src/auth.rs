//! Fallback-ingest authentication helpers.

use sap_auth::middleware::AuthenticatedSession;
use sap_live_core::types::SessionId;

/// Cross-check that the authenticated session matches the URL path session ID.
///
/// A token minted for session A must never authorize a request to session B's
/// endpoint path — this prevents cross-session token reuse.
pub(crate) fn session_matches(auth: &AuthenticatedSession, path: SessionId) -> bool {
    auth.session_id == path
}

#[cfg(test)]
mod tests {
    use super::*;
    use sap_live_core::types::SessionId;

    #[test]
    fn matching_session_returns_true() {
        let sid = SessionId::new();
        let auth = AuthenticatedSession { session_id: sid };
        assert!(session_matches(&auth, sid));
    }

    #[test]
    fn mismatched_session_returns_false() {
        let sid_a = SessionId::new();
        let sid_b = SessionId::new();
        let auth = AuthenticatedSession { session_id: sid_a };
        assert!(!session_matches(&auth, sid_b));
    }
}
