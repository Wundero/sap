//! Redis pub/sub wire messages shared between live services.

use serde::{Deserialize, Serialize};

use crate::events::{CorrectionSpan, CorrectionWindow};

/// Turn-finalized message published to Redis channel `session:{id}:turns`.
///
/// Emitted by `live-gateway` when a turn ends; consumed by
/// `live-correction-worker` to accumulate correction windows.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TurnMessage {
    /// Session identifier (UUID string).
    pub session_id: String,
    /// Server-assigned stream identifier this turn belongs to.
    #[serde(default)]
    pub stream_id: String,
    /// Zero-based channel index within the stream.
    #[serde(default)]
    pub channel: u8,
    /// Server-assigned turn identifier.
    pub turn_id: String,
    /// Turn start timestamp in seconds.
    pub start_ts: f64,
    /// Turn end timestamp in seconds.
    pub end_ts: f64,
    /// Turn duration in seconds (`end_ts - start_ts`).
    pub duration_seconds: f64,
    /// The fast-tier final transcript text for this turn.
    pub text: String,
}

/// Correction message published to Redis channel `session:{id}:corrections`.
///
/// Emitted by `live-correction-worker`; relayed by `live-gateway` to the
/// client WebSocket as a `correction` event.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CorrectionMessage {
    /// Session identifier (UUID string).
    pub session_id: String,
    /// Server-assigned stream identifier the corrected text belongs to.
    #[serde(default)]
    pub stream_id: String,
    /// Zero-based channel index within the stream.
    #[serde(default)]
    pub channel: u8,
    /// The audio time range that was re-decoded.
    pub window: CorrectionWindow,
    /// The character-offset correction spans to apply.
    pub spans: Vec<CorrectionSpan>,
}

#[cfg(test)]
#[allow(clippy::wildcard_imports)]
mod tests {
    use super::*;

    #[test]
    fn turn_message_roundtrip() {
        let msg = TurnMessage {
            session_id: "s1".into(),
            stream_id: "0".into(),
            channel: 0,
            turn_id: "s1:0".into(),
            start_ts: 1.0,
            end_ts: 4.5,
            duration_seconds: 3.5,
            text: "hello world".into(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: TurnMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);
    }

    #[test]
    fn correction_message_roundtrip() {
        let msg = CorrectionMessage {
            session_id: "s1".into(),
            stream_id: "0".into(),
            channel: 0,
            window: CorrectionWindow {
                start_ts: 1.0,
                end_ts: 4.5,
            },
            spans: vec![CorrectionSpan {
                start_char: 0,
                end_char: 5,
                old_text: "helo".into(),
                new_text: "hello".into(),
            }],
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: CorrectionMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);
    }
}
