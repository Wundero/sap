//! Conversation state machine and Redis persistence.
//!
//! A [`ConversationRecord`] wraps one underlying live session with the
//! conversation-level state machine from the PRD §4.2:
//! `listening_for_wake → conversation_active → stopped` (with an optional
//! direct `listening_for_wake → stopped` transition for explicit stop during
//! wake-gated listening). `stopped` is terminal.
//!
//! [`ConversationStore`] persists records to Redis as a single-field hash
//! (`conversation:{id}` → `record` = JSON). It is intentionally free of auth
//! assumptions: conversation tokens are minted later by the routes layer.

use std::collections::HashMap;

use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use serde::{Deserialize, Serialize};

/// The conversation lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationState {
    /// Audio streams in; wake-phrase matching runs; nothing else is emitted.
    ListeningForWake,
    /// Normal turn-based behavior plus barge-in, turn-taking, and
    /// end-of-thought monitoring.
    ConversationActive,
    /// Terminal. No further audio processing; the underlying session lifecycle
    /// is unaffected.
    Stopped,
}

/// What happens when end-of-thought fires.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EndOfThoughtMode {
    /// Emit `end_of_thought`; conversation stays active until explicit stop.
    #[default]
    SignalOnly,
    /// Transition the conversation to `stopped` automatically.
    AutoStop,
}

/// Persistent per-conversation record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConversationRecord {
    /// Server-assigned conversation identifier (UUID string).
    pub conversation_id: String,
    /// Identifier of the underlying live session this conversation wraps.
    pub session_id: String,
    /// Access token minted for the conversation's streams.
    pub session_access_token: String,
    /// Current conversation state.
    pub state: ConversationState,
    /// Configured wake phrases (empty ⇒ skip `listening_for_wake`).
    pub wake_phrases: Vec<String>,
    /// Fuzzy-match tolerance (fraction of phrase length, `0.0..=1.0`).
    pub wake_phrase_tolerance: f64,
    /// End-of-thought outcome mode.
    pub end_of_thought_mode: EndOfThoughtMode,
    /// End-of-thought silence threshold, in seconds.
    pub end_of_thought_silence_threshold_seconds: f64,
    /// Whether barge-in proactively cancels in-flight TTS.
    pub barge_in_auto_cancel: bool,
    /// Caller-supplied grouping identifier for usage metrics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_id: Option<String>,
    /// Caller-supplied JSON metadata for usage metrics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
    /// Server-side creation timestamp.
    pub created_at: chrono::DateTime<chrono::Utc>,
}

impl ConversationRecord {
    /// Initial state given the configured wake phrases: empty list starts
    /// directly in [`ConversationState::ConversationActive`], otherwise
    /// [`ConversationState::ListeningForWake`].
    #[must_use]
    pub fn initial_state(wake_phrases: &[String]) -> ConversationState {
        if wake_phrases.is_empty() {
            ConversationState::ConversationActive
        } else {
            ConversationState::ListeningForWake
        }
    }

    /// Whether a transition from `from` to `to` is allowed by the state machine.
    ///
    /// Allowed transitions:
    /// - `ListeningForWake → ConversationActive`
    /// - `ListeningForWake → Stopped`
    /// - `ConversationActive → Stopped`
    ///
    /// `Stopped` is terminal: no transitions out.
    #[must_use]
    pub fn can_transition(from: ConversationState, to: ConversationState) -> bool {
        matches!(
            (from, to),
            (
                ConversationState::ListeningForWake,
                ConversationState::ConversationActive
            ) | (
                ConversationState::ListeningForWake,
                ConversationState::Stopped
            ) | (
                ConversationState::ConversationActive,
                ConversationState::Stopped
            )
        )
    }

    /// Whether this record is in the terminal [`ConversationState::Stopped`] state.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        self.state == ConversationState::Stopped
    }

    /// Attempt to transition this record to `to`.
    ///
    /// Returns `true` if the transition was applied, `false` if it is not
    /// allowed (the state is left unchanged).
    pub fn apply(&mut self, to: ConversationState) -> bool {
        if Self::can_transition(self.state, to) {
            self.state = to;
            true
        } else {
            false
        }
    }
}

/// Redis persistence for [`ConversationRecord`]s.
///
/// Records are stored as a hash at key `conversation:{id}` with a single
/// `record` field holding the full JSON-serialized record.
pub struct ConversationStore {
    conn: ConnectionManager,
}

impl ConversationStore {
    /// Create a store over the given Redis connection manager.
    #[must_use]
    pub fn new(conn: ConnectionManager) -> Self {
        Self { conn }
    }

    /// Redis key for a conversation's record.
    #[must_use]
    pub fn key(conversation_id: &str) -> String {
        format!("conversation:{conversation_id}")
    }

    /// Persist (or overwrite) a record.
    ///
    /// # Errors
    ///
    /// Returns a [`redis::RedisError`] on serialization or Redis failure.
    pub async fn store(&self, record: &ConversationRecord) -> Result<(), redis::RedisError> {
        let json = serde_json::to_string(record).map_err(serde_to_redis)?;
        let mut conn = self.conn.clone();
        conn.hset(Self::key(&record.conversation_id), RECORD_FIELD, json)
            .await
    }

    /// Load a record by conversation id, or `None` when it does not exist.
    ///
    /// # Errors
    ///
    /// Returns a [`redis::RedisError`] on Redis failure or deserialization.
    pub async fn load(
        &self,
        conversation_id: &str,
    ) -> Result<Option<ConversationRecord>, redis::RedisError> {
        let mut conn = self.conn.clone();
        let map: HashMap<String, String> = conn.hgetall(Self::key(conversation_id)).await?;
        match map.get(RECORD_FIELD) {
            Some(json) => Ok(Some(serde_json::from_str(json).map_err(serde_to_redis)?)),
            None => Ok(None),
        }
    }

    /// Update a conversation's state. No-op when the conversation is unknown.
    ///
    /// # Errors
    ///
    /// Returns a [`redis::RedisError`] on Redis failure or deserialization.
    pub async fn set_state(
        &self,
        conversation_id: &str,
        state: ConversationState,
    ) -> Result<(), redis::RedisError> {
        let mut record = match self.load(conversation_id).await? {
            Some(record) => record,
            None => return Ok(()),
        };
        record.state = state;
        self.store(&record).await
    }

    /// Delete a conversation's record.
    ///
    /// # Errors
    ///
    /// Returns a [`redis::RedisError`] on Redis failure.
    pub async fn delete(&self, conversation_id: &str) -> Result<(), redis::RedisError> {
        let mut conn = self.conn.clone();
        conn.del(Self::key(conversation_id)).await
    }
}

/// Hash field holding the serialized record.
const RECORD_FIELD: &str = "record";

/// Convert a serialization error into a [`redis::RedisError`].
fn serde_to_redis(e: serde_json::Error) -> redis::RedisError {
    redis::RedisError::from((redis::ErrorKind::TypeError, "serialization", e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_state_with_empty_phrases_is_active() {
        assert_eq!(
            ConversationRecord::initial_state(&[]),
            ConversationState::ConversationActive
        );
    }

    #[test]
    fn initial_state_with_phrases_is_listening_for_wake() {
        let phrases = vec!["hey sap".to_string()];
        assert_eq!(
            ConversationRecord::initial_state(&phrases),
            ConversationState::ListeningForWake
        );
    }

    #[test]
    fn can_transition_allows_documented_edges() {
        assert!(ConversationRecord::can_transition(
            ConversationState::ListeningForWake,
            ConversationState::ConversationActive
        ));
        assert!(ConversationRecord::can_transition(
            ConversationState::ListeningForWake,
            ConversationState::Stopped
        ));
        assert!(ConversationRecord::can_transition(
            ConversationState::ConversationActive,
            ConversationState::Stopped
        ));
    }

    #[test]
    fn can_transition_rejects_undefined_edges() {
        // Stopped is terminal.
        assert!(!ConversationRecord::can_transition(
            ConversationState::Stopped,
            ConversationState::ConversationActive
        ));
        assert!(!ConversationRecord::can_transition(
            ConversationState::Stopped,
            ConversationState::ListeningForWake
        ));
        assert!(!ConversationRecord::can_transition(
            ConversationState::Stopped,
            ConversationState::Stopped
        ));
        // No backwards or self transitions elsewhere.
        assert!(!ConversationRecord::can_transition(
            ConversationState::ConversationActive,
            ConversationState::ListeningForWake
        ));
        assert!(!ConversationRecord::can_transition(
            ConversationState::ConversationActive,
            ConversationState::ConversationActive
        ));
        assert!(!ConversationRecord::can_transition(
            ConversationState::ListeningForWake,
            ConversationState::ListeningForWake
        ));
    }

    #[test]
    fn apply_when_allowed_transitions_and_returns_true() {
        let mut record = record(ConversationState::ListeningForWake);
        assert!(record.apply(ConversationState::ConversationActive));
        assert_eq!(record.state, ConversationState::ConversationActive);
    }

    #[test]
    fn apply_when_terminal_returns_false() {
        let mut record = record(ConversationState::Stopped);
        assert!(record.is_terminal());
        assert!(!record.apply(ConversationState::ConversationActive));
        assert_eq!(record.state, ConversationState::Stopped);
    }

    #[test]
    fn is_terminal_only_for_stopped() {
        assert!(!record(ConversationState::ListeningForWake).is_terminal());
        assert!(!record(ConversationState::ConversationActive).is_terminal());
        assert!(record(ConversationState::Stopped).is_terminal());
    }

    #[test]
    fn state_serializes_snake_case() {
        assert_eq!(
            serde_json::to_string(&ConversationState::ListeningForWake).unwrap(),
            r#""listening_for_wake""#
        );
        assert_eq!(
            serde_json::to_string(&ConversationState::ConversationActive).unwrap(),
            r#""conversation_active""#
        );
        assert_eq!(
            serde_json::to_string(&ConversationState::Stopped).unwrap(),
            r#""stopped""#
        );
    }

    #[test]
    fn end_of_thought_mode_default_is_signal_only() {
        assert_eq!(EndOfThoughtMode::default(), EndOfThoughtMode::SignalOnly);
    }

    #[test]
    fn record_roundtrips_through_json() {
        let record = record(ConversationState::ConversationActive);
        let json = serde_json::to_string(&record).unwrap();
        let back: ConversationRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(record, back);
    }

    #[test]
    fn store_key_prefixed_with_conversation() {
        assert_eq!(ConversationStore::key("abc-123"), "conversation:abc-123");
    }

    fn record(state: ConversationState) -> ConversationRecord {
        ConversationRecord {
            conversation_id: "conv-1".to_string(),
            session_id: "session-1".to_string(),
            session_access_token: "token".to_string(),
            state,
            wake_phrases: vec!["hey sap".to_string()],
            wake_phrase_tolerance: 0.3,
            end_of_thought_mode: EndOfThoughtMode::SignalOnly,
            end_of_thought_silence_threshold_seconds: 8.0,
            barge_in_auto_cancel: true,
            external_id: None,
            metadata: None,
            created_at: chrono::Utc::now(),
        }
    }
}
