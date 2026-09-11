//! Internal text events produced by a live recognition engine.

use sap_live_core::events::LiveEvent;
use serde::{Deserialize, Serialize};

/// Internal text event produced by a [`LiveEngine`](super::engine::LiveEngine).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LiveTextEvent {
    /// Event type: `PartialText`, `FinalText`, or `TurnEnd`.
    pub event_type: String,
    /// Transcription text (empty for `TurnEnd`).
    pub text: String,
    /// Optional start timestamp in seconds.
    pub start_ts: Option<f64>,
    /// Optional end timestamp in seconds.
    pub end_ts: Option<f64>,
}

impl LiveTextEvent {
    /// Create a partial-text event.
    pub fn partial_text(text: impl Into<String>, start_ts: f64) -> Self {
        Self {
            event_type: "PartialText".to_string(),
            text: text.into(),
            start_ts: Some(start_ts),
            end_ts: None,
        }
    }

    /// Create a final-text event.
    pub fn final_text(text: impl Into<String>, start_ts: f64) -> Self {
        Self {
            event_type: "FinalText".to_string(),
            text: text.into(),
            start_ts: Some(start_ts),
            end_ts: None,
        }
    }

    /// Create a turn-end event.
    pub fn turn_end() -> Self {
        Self {
            event_type: "TurnEnd".to_string(),
            text: String::new(),
            start_ts: None,
            end_ts: None,
        }
    }

    /// Convert into a [`LiveEvent`] for WebSocket emission.
    #[must_use]
    pub fn into_live_event(self) -> LiveEvent {
        let ts = self.start_ts.unwrap_or(0.0);
        match self.event_type.as_str() {
            "PartialText" => LiveEvent::PartialText {
                stream_id: String::new(),
                channel: 0,
                text: self.text,
                ts,
                word_refs: None,
            },
            "FinalText" => LiveEvent::FinalText {
                stream_id: String::new(),
                channel: 0,
                text: self.text,
                ts,
                word_refs: None,
            },
            _ => LiveEvent::TurnEnd {
                stream_id: String::new(),
                channel: 0,
                ts,
            },
        }
    }
}

#[cfg(test)]
#[allow(clippy::wildcard_imports)]
mod tests {
    use super::*;

    #[test]
    fn live_text_event_into_live_event() {
        let event = LiveTextEvent::partial_text("hello", 1.5);
        let live = event.into_live_event();
        assert_eq!(
            live,
            LiveEvent::PartialText {
                stream_id: String::new(),
                channel: 0,
                text: "hello".into(),
                ts: 1.5,
                word_refs: None,
            }
        );
    }
}
