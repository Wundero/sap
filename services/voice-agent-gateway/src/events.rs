//! Conversation event and admin-command wire types.
//!
//! [`ConversationEvent`]s flow server → client/admin streams; [`AdminCommand`]s
//! flow admin → server. Both are JSON-tagged enums discriminated by a `"type"`
//! field. [`OutboundFrame`] is the transport-level frame shape handed to the
//! dual-delivery hub.

use serde::{Deserialize, Serialize};

/// A conversation-level event emitted to the admin (and, for a subset, the
/// client) stream.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ConversationEvent {
    /// The wake phrase matched; the conversation transitions to active.
    WakeDetected {
        /// The configured phrase that matched.
        matched_phrase: String,
    },
    /// The user started speaking while agent audio was playing.
    BargeIn,
    /// End-of-thought fired (signal-only mode).
    EndOfThought,
    /// The conversation stopped (terminal).
    Stopped,
}

/// A command sent from the admin stream to the server.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AdminCommand {
    /// Equivalent to `POST /v1/conversations/{id}/stop`.
    StopConversation,
    /// Explicit cancellation of an in-flight TTS stream.
    CancelAgentAudio {
        /// The TTS request to cancel.
        tts_request_id: String,
    },
    /// Additive registration: Phase 20 publishes raw audio bytes with no
    /// `tts_request_id`, so the admin announces when agent audio begins.
    AgentAudioStarted {
        /// The TTS request now streaming agent audio.
        tts_request_id: String,
    },
    /// Agent audio playback ended.
    AgentAudioEnded,
}

/// Parse an admin → server text frame into an [`AdminCommand`].
///
/// Returns `None` for unknown or malformed input.
#[must_use]
pub fn parse_admin_command(text: &str) -> Option<AdminCommand> {
    serde_json::from_str(text).ok()
}

/// A frame destined for a conversation client stream.
#[derive(Debug, Clone, PartialEq)]
pub enum OutboundFrame {
    /// A JSON event, delivered as a text frame.
    Json(serde_json::Value),
    /// Raw audio bytes, delivered as a binary frame.
    Binary(Vec<u8>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_detected_roundtrip() {
        let event = ConversationEvent::WakeDetected {
            matched_phrase: "hey sap".to_string(),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains(r#""type":"wake_detected""#));
        let back: ConversationEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(event, back);
    }

    #[test]
    fn unit_variants_roundtrip() {
        for (event, expected) in [
            (ConversationEvent::BargeIn, r#"{"type":"barge_in"}"#),
            (
                ConversationEvent::EndOfThought,
                r#"{"type":"end_of_thought"}"#,
            ),
            (ConversationEvent::Stopped, r#"{"type":"stopped"}"#),
        ] {
            let json = serde_json::to_string(&event).unwrap();
            assert_eq!(json, expected);
            let back: ConversationEvent = serde_json::from_str(&json).unwrap();
            assert_eq!(event, back);
        }
    }

    #[test]
    fn admin_commands_roundtrip() {
        let cases: Vec<AdminCommand> = vec![
            AdminCommand::StopConversation,
            AdminCommand::CancelAgentAudio {
                tts_request_id: "req-1".to_string(),
            },
            AdminCommand::AgentAudioStarted {
                tts_request_id: "req-2".to_string(),
            },
            AdminCommand::AgentAudioEnded,
        ];
        for command in cases {
            let json = serde_json::to_string(&command).unwrap();
            let back: AdminCommand = serde_json::from_str(&json).unwrap();
            assert_eq!(command, back);
        }
    }

    #[test]
    fn parse_stop_conversation() {
        assert_eq!(
            parse_admin_command(r#"{"type":"stop_conversation"}"#),
            Some(AdminCommand::StopConversation)
        );
    }

    #[test]
    fn parse_cancel_agent_audio() {
        assert_eq!(
            parse_admin_command(r#"{"type":"cancel_agent_audio","tts_request_id":"req-9"}"#),
            Some(AdminCommand::CancelAgentAudio {
                tts_request_id: "req-9".to_string()
            })
        );
    }

    #[test]
    fn parse_unknown_type_returns_none() {
        assert_eq!(parse_admin_command(r#"{"type":"explode"}"#), None);
    }

    #[test]
    fn parse_malformed_returns_none() {
        assert_eq!(parse_admin_command("not json"), None);
        assert_eq!(parse_admin_command(""), None);
    }
}
