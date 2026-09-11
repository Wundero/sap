use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Session identifier (wraps UUID).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionId(pub Uuid);

impl SessionId {
    /// Create a new random SessionId.
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<Uuid> for SessionId {
    fn from(id: Uuid) -> Self {
        Self(id)
    }
}

impl From<SessionId> for Uuid {
    fn from(id: SessionId) -> Uuid {
        id.0
    }
}

/// Session lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// Session is active and accepting audio.
    Open,
    /// Session has been closed by the client.
    Closed,
    /// Session is awaiting final processing before expiring.
    AwaitingCloseAndProcess,
    /// Session has been submitted to the async pipeline; its recording is the
    /// source of an in-flight (or completed) transcription job.
    Submitted,
    /// Session has expired.
    Expired,
}

/// A complete turn in the conversation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Turn {
    /// Unique turn identifier.
    pub turn_id: String,
    /// Server-assigned stream identifier this turn belongs to.
    #[serde(default)]
    pub stream_id: String,
    /// Zero-based channel index within the stream.
    #[serde(default)]
    pub channel: u8,
    /// Start timestamp in seconds.
    pub start_ts: f64,
    /// End timestamp in seconds.
    pub end_ts: f64,
    /// Detected language code (e.g. "en", "ja").
    pub language: String,
    /// The complete transcription text for this turn.
    pub text: String,
}

/// Configuration for rolling correction.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RollingCorrectionConfig {
    /// Whether rolling correction is enabled.
    pub enabled: bool,
    /// The correction mode (window lifetime or turn count).
    pub mode: CorrectionMode,
}

/// The strategy used for rolling correction.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CorrectionMode {
    /// Correct based on a sliding time window (in seconds).
    WindowLifetime(u32),
    /// Correct based on a fixed number of turns.
    TurnCount(u32),
}

impl Default for RollingCorrectionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: CorrectionMode::WindowLifetime(60),
        }
    }
}

#[cfg(test)]
#[allow(clippy::wildcard_imports)]
mod tests {
    use super::*;

    #[test]
    fn session_id_serde_roundtrip() {
        let id = SessionId::new();
        let json = serde_json::to_string(&id).unwrap();
        let back: SessionId = serde_json::from_str(&json).unwrap();
        assert_eq!(id, back);
    }

    #[test]
    fn session_state_serde() {
        let states = vec![
            (SessionState::Open, "\"open\""),
            (SessionState::Closed, "\"closed\""),
            (
                SessionState::AwaitingCloseAndProcess,
                "\"awaiting_close_and_process\"",
            ),
            (SessionState::Submitted, "\"submitted\""),
            (SessionState::Expired, "\"expired\""),
        ];
        for (state, expected) in states {
            let json = serde_json::to_string(&state).unwrap();
            assert_eq!(json, expected);
            let back: SessionState = serde_json::from_str(&json).unwrap();
            assert_eq!(state, back);
        }
    }

    #[test]
    fn rolling_correction_config_default() {
        let config = RollingCorrectionConfig::default();
        assert!(config.enabled);
        assert!(matches!(config.mode, CorrectionMode::WindowLifetime(60)));
    }
}
