use serde::{Deserialize, Serialize};

/// A span in the transcript text that was corrected.
///
/// Offsets are character positions into the fast-tier transcript of the
/// correction window. `old_text`/`new_text` encode the edit kind implicitly:
/// replace (both non-empty), insert (`old_text` empty), or delete (`new_text`
/// empty).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CorrectionSpan {
    /// Character offset where the correction starts.
    pub start_char: usize,
    /// Character offset where the correction ends.
    pub end_char: usize,
    /// The original (incorrect) text.
    pub old_text: String,
    /// The corrected text.
    pub new_text: String,
}

/// The audio time range a rolling-correction pass re-decoded.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CorrectionWindow {
    /// Window start timestamp in seconds.
    pub start_ts: f64,
    /// Window end timestamp in seconds.
    pub end_ts: f64,
}

/// All WebSocket event types, tagged by "type" field in JSON.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LiveEvent {
    /// A new turn has started with the detected language.
    TurnStart {
        /// The detected language code, or `None` when identification failed
        /// (caller routes to the fallback model).
        language: Option<String>,
        /// Language-identification confidence (0.0–1.0), or `None` when the
        /// LID model produced no confidence.
        confidence: Option<f32>,
        /// Turn start timestamp in seconds.
        ts: f64,
    },
    /// Partial (interim) transcription text.
    PartialText {
        /// The partial transcription text.
        text: String,
        /// Timestamp in seconds.
        ts: f64,
        /// Optional word-level references.
        word_refs: Option<Vec<WordRef>>,
    },
    /// Final transcription text for the current segment.
    FinalText {
        /// The final transcription text.
        text: String,
        /// Timestamp in seconds.
        ts: f64,
        /// Optional word-level references.
        word_refs: Option<Vec<WordRef>>,
    },
    /// The current turn has ended.
    TurnEnd {
        /// Turn end timestamp in seconds.
        ts: f64,
    },
    /// Rolling correction spans for previously-finalized text.
    Correction {
        /// The audio time range that was re-decoded.
        window: Option<CorrectionWindow>,
        /// The corrected spans.
        spans: Vec<CorrectionSpan>,
    },
    /// Acknowledgment from the server for a received chunk.
    Ack {
        /// The highest sequence index acknowledged.
        watermark: u32,
    },
    /// Request to refresh the access token.
    AuthRefresh {
        /// The new access token.
        access_token: String,
    },
}

/// Reference to a word in the audio timeline.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WordRef {
    /// The word text.
    pub word: String,
    /// Start time in seconds.
    pub start: f64,
    /// End time in seconds.
    pub end: f64,
    /// Confidence score (0.0 to 1.0).
    pub confidence: f64,
}

#[cfg(test)]
#[allow(clippy::wildcard_imports)]
mod tests {
    use super::*;

    #[test]
    fn turn_start_roundtrip() {
        let event = LiveEvent::TurnStart {
            language: Some("en".into()),
            confidence: Some(0.9),
            ts: 1.0,
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("\"type\":\"turn_start\""));
        let back: LiveEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(event, back);
    }

    #[test]
    fn turn_end_roundtrip() {
        let event = LiveEvent::TurnEnd { ts: 2.5 };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("\"type\":\"turn_end\""));
        let back: LiveEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(event, back);
    }

    #[test]
    fn partial_text_roundtrip() {
        let event = LiveEvent::PartialText {
            text: "hello".into(),
            ts: 1.5,
            word_refs: None,
        };
        let json = serde_json::to_string(&event).unwrap();
        let back: LiveEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(event, back);
    }

    #[test]
    fn correction_roundtrip() {
        let event = LiveEvent::Correction {
            window: Some(CorrectionWindow {
                start_ts: 1.0,
                end_ts: 3.0,
            }),
            spans: vec![CorrectionSpan {
                start_char: 0,
                end_char: 5,
                old_text: "helo".into(),
                new_text: "hello".into(),
            }],
        };
        let json = serde_json::to_string(&event).unwrap();
        let back: LiveEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(event, back);
    }
}
