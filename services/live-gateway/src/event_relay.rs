//! Partial/final text event relay and turn transcript accumulation.
//!
//! Model services emit [`LiveEvent`] JSON (tagged by `type`, `snake_case`);
//! this module parses those payloads and accumulates final text into a
//! per-turn transcript. Wire event types are reused from
//! `sap_live_core::events` unchanged — [`sap_live_core::events::WordRef`]
//! passes through verbatim (no `index` field; that is a Phase 15 concern and
//! ASR models emit no word-level refs today).

use sap_live_core::events::LiveEvent;

use crate::model_router::ModelType;

/// Transcript of a single turn, accumulated from relayed model events.
#[derive(Debug, Clone)]
pub struct TurnTranscript {
    /// Zero-based index of this turn within the session.
    pub turn_index: u32,
    /// Server-assigned turn identifier.
    pub turn_id: String,
    /// Detected language for the turn, if known.
    pub language: Option<String>,
    /// Turn start timestamp in seconds.
    pub start_ts: f64,
    /// Turn end timestamp in seconds, set by [`Self::finish_turn`].
    pub end_ts: f64,
    /// Final text for the turn, if a final event arrived before the turn ended.
    pub final_text: Option<String>,
    /// ASR model tier that produced the transcript.
    pub model_type: ModelType,
}

/// Accumulates per-turn transcripts from relayed final-text events.
pub struct TranscriptAccumulator {
    turns: Vec<TurnTranscript>,
    next_index: u32,
}

impl TranscriptAccumulator {
    /// Creates an empty accumulator.
    #[must_use]
    pub fn new() -> Self {
        Self {
            turns: Vec::new(),
            next_index: 0,
        }
    }

    /// Opens a new turn and returns its transcript for mutation.
    pub fn begin_turn(
        &mut self,
        turn_id: String,
        language: Option<String>,
        start_ts: f64,
        model_type: ModelType,
    ) -> &mut TurnTranscript {
        let turn_index = self.next_index;
        self.next_index += 1;
        self.turns.push(TurnTranscript {
            turn_index,
            turn_id,
            language,
            start_ts,
            end_ts: start_ts,
            final_text: None,
            model_type,
        });
        let last = self.turns.len() - 1;
        &mut self.turns[last]
    }

    /// Stores the final text and end timestamp on the most recent turn.
    ///
    /// Logs a warning and does nothing when no turn is open.
    pub fn finish_turn(&mut self, final_text: Option<String>, end_ts: f64) {
        match self.turns.last_mut() {
            Some(turn) => {
                turn.final_text = final_text;
                turn.end_ts = end_ts;
            }
            None => tracing::warn!("finish_turn called with no open turn"),
        }
    }

    /// Returns all accumulated turn transcripts in creation order.
    #[must_use]
    pub fn turns(&self) -> &[TurnTranscript] {
        &self.turns
    }
}

impl Default for TranscriptAccumulator {
    fn default() -> Self {
        Self::new()
    }
}

/// Parses a raw model-service JSON message into a [`LiveEvent`].
///
/// Returns `None` when the payload is not valid JSON or carries an unknown
/// `type` tag (serde rejects unknown variants); the failure is logged and the
/// caller should ignore the message.
pub fn parse_model_message(raw: &str) -> Option<LiveEvent> {
    match serde_json::from_str(raw) {
        Ok(event) => Some(event),
        Err(error) => {
            tracing::warn!(%error, "dropping unparseable model message");
            None
        }
    }
}

/// Returns `true` when the event carries transcription text.
#[must_use]
pub fn is_text_event(event: &LiveEvent) -> bool {
    matches!(
        event,
        LiveEvent::PartialText { .. } | LiveEvent::FinalText { .. }
    )
}
