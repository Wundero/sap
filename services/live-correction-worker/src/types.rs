//! Shared domain types for the live correction worker.

use serde::{Deserialize, Serialize};

/// A finalized turn as consumed by the correction trigger.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnRecord {
    /// Server-assigned turn identifier.
    pub turn_id: String,
    /// Server-assigned stream identifier this turn belongs to.
    pub stream_id: String,
    /// Zero-based channel index within the stream.
    pub channel: u8,
    /// Turn start timestamp in seconds.
    pub start_ts: f64,
    /// Turn end timestamp in seconds.
    pub end_ts: f64,
    /// Turn duration in seconds.
    pub duration_seconds: f64,
    /// The fast-tier final transcript text for this turn.
    pub text: String,
}

impl From<sap_live_core::messages::TurnMessage> for TurnRecord {
    fn from(msg: sap_live_core::messages::TurnMessage) -> Self {
        Self {
            turn_id: msg.turn_id,
            stream_id: msg.stream_id,
            channel: msg.channel,
            start_ts: msg.start_ts,
            end_ts: msg.end_ts,
            duration_seconds: msg.duration_seconds,
            text: msg.text,
        }
    }
}

/// The correction trigger strategy.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TriggerMode {
    /// Correct after a cumulative turn duration reaches `window_lifetime_seconds`.
    WindowLifetime {
        /// Window lifetime in seconds.
        window_lifetime_seconds: f64,
    },
    /// Correct after `turn_count` turns accumulate.
    TurnCount {
        /// Number of turns per correction window.
        turn_count: u32,
    },
}

/// Persisted trigger accumulator state, restored across worker restarts.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
pub struct TriggerState {
    /// Accumulated turn duration in seconds (window-lifetime mode).
    pub accumulated_duration_seconds: f64,
    /// Accumulated turn count (turn-count mode).
    pub accumulated_turns: u32,
}

/// A correction window returned by the trigger when it fires.
#[derive(Debug, Clone, PartialEq)]
pub struct TriggeredWindow {
    /// Server-assigned stream identifier of the windowed turns.
    pub stream_id: String,
    /// Zero-based channel index of the windowed turns.
    pub channel: u8,
    /// Window start timestamp in seconds (first turn's start).
    pub start_ts: f64,
    /// Window end timestamp in seconds (last turn's end).
    pub end_ts: f64,
    /// Turn identifiers encompassed by this window.
    pub turn_ids: Vec<String>,
    /// Space-joined fast-tier text of every turn in the window.
    pub fast_text: String,
}

#[cfg(test)]
#[allow(clippy::wildcard_imports)]
mod tests {
    use super::*;

    #[test]
    fn turn_record_from_message() {
        let msg = sap_live_core::messages::TurnMessage {
            session_id: "s1".into(),
            stream_id: "2".into(),
            channel: 3,
            turn_id: "s1:0".into(),
            start_ts: 1.0,
            end_ts: 4.0,
            duration_seconds: 3.0,
            text: "hello".into(),
        };
        let record = TurnRecord::from(msg);
        assert_eq!(record.turn_id, "s1:0");
        assert_eq!(record.stream_id, "2");
        assert_eq!(record.channel, 3);
        assert_eq!(record.start_ts, 1.0);
        assert_eq!(record.end_ts, 4.0);
        assert_eq!(record.duration_seconds, 3.0);
        assert_eq!(record.text, "hello");
    }

    #[test]
    fn trigger_state_defaults_zero() {
        let state = TriggerState::default();
        assert_eq!(state.accumulated_duration_seconds, 0.0);
        assert_eq!(state.accumulated_turns, 0);
    }

    #[test]
    fn trigger_state_serde_roundtrip() {
        let state = TriggerState {
            accumulated_duration_seconds: 12.5,
            accumulated_turns: 3,
        };
        let json = serde_json::to_string(&state).unwrap();
        let back: TriggerState = serde_json::from_str(&json).unwrap();
        assert_eq!(state, back);
    }
}
