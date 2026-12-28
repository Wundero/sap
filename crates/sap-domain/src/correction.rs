//! Rolling correction configuration and stable correction references.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::SessionId;

/// Minimum allowed rolling-correction window lifetime in seconds.
pub const MIN_WINDOW_LIFETIME_SECONDS: u64 = 15;
/// Maximum allowed rolling-correction window lifetime in seconds (15 minutes).
pub const MAX_WINDOW_LIFETIME_SECONDS: u64 = 900;
/// Default rolling-correction window lifetime in seconds.
pub const DEFAULT_WINDOW_LIFETIME_SECONDS: u64 = 30;
/// Minimum allowed turn count for rolling correction.
pub const MIN_TURN_COUNT: u32 = 5;
/// Maximum allowed turn count for rolling correction.
pub const MAX_TURN_COUNT: u32 = 50;

/// How a session decides when to re-transcribe completed turns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CorrectionMode {
    /// Trigger after accumulated completed-turn duration reaches the threshold.
    WindowLifetime {
        /// Threshold in seconds, within 15..=900.
        window_lifetime_seconds: u64,
    },
    /// Trigger after this many completed turns.
    TurnCount {
        /// Threshold within 5..=50.
        turn_count: u32,
    },
}

/// Per-session opt-in configuration for rolling correction.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RollingCorrectionConfig {
    /// Whether rolling correction is enabled.
    pub enabled: bool,
    /// Trigger mode; required when enabled.
    pub mode: Option<CorrectionMode>,
}

impl RollingCorrectionConfig {
    /// Parses and validates the session `rolling_correction` JSON object.
    ///
    /// # Errors
    ///
    /// Returns a message when the object is not a valid configuration.
    pub fn parse(value: &Value) -> Result<Self, String> {
        if value.is_null() {
            return Ok(Self::default());
        }
        let Some(object) = value.as_object() else {
            return Err("rolling_correction must be an object".into());
        };
        let enabled = match object.get("enabled") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => return Err("rolling_correction.enabled must be a boolean".into()),
        };
        let window_value = object
            .get("window_lifetime_seconds")
            .filter(|value| !value.is_null());
        let turn_value = object.get("turn_count").filter(|value| !value.is_null());
        if window_value.is_some() && turn_value.is_some() {
            return Err(
                "rolling_correction cannot set both window_lifetime_seconds and turn_count".into(),
            );
        }
        if !enabled {
            return Ok(Self {
                enabled: false,
                mode: None,
            });
        }
        let mode_value = object
            .get("mode")
            .and_then(Value::as_str)
            .ok_or("rolling_correction.mode is required when enabled")?;
        let mode = match mode_value {
            "window_lifetime" => {
                let seconds = match window_value {
                    None => DEFAULT_WINDOW_LIFETIME_SECONDS,
                    Some(Value::Number(number)) => number
                        .as_u64()
                        .ok_or("rolling_correction.window_lifetime_seconds must be an integer")?,
                    Some(_) => {
                        return Err(
                            "rolling_correction.window_lifetime_seconds must be an integer".into(),
                        );
                    }
                };
                if !(MIN_WINDOW_LIFETIME_SECONDS..=MAX_WINDOW_LIFETIME_SECONDS).contains(&seconds) {
                    return Err(format!(
                        "rolling_correction.window_lifetime_seconds must be between {MIN_WINDOW_LIFETIME_SECONDS} and {MAX_WINDOW_LIFETIME_SECONDS}"
                    ));
                }
                CorrectionMode::WindowLifetime {
                    window_lifetime_seconds: seconds,
                }
            }
            "turn_count" => {
                let count = turn_value
                    .ok_or("rolling_correction.turn_count is required for turn_count mode")?;
                let Value::Number(number) = count else {
                    return Err("rolling_correction.turn_count must be an integer".into());
                };
                let count = number
                    .as_u64()
                    .and_then(|value| u32::try_from(value).ok())
                    .ok_or("rolling_correction.turn_count must be an integer")?;
                if !(MIN_TURN_COUNT..=MAX_TURN_COUNT).contains(&count) {
                    return Err(format!(
                        "rolling_correction.turn_count must be between {MIN_TURN_COUNT} and {MAX_TURN_COUNT}"
                    ));
                }
                CorrectionMode::TurnCount { turn_count: count }
            }
            other => return Err(format!("unknown rolling_correction.mode: {other}")),
        };
        Ok(Self {
            enabled: true,
            mode: Some(mode),
        })
    }

    /// Reads and validates the configuration embedded in a session policy.
    ///
    /// Invalid stored values are treated as disabled.
    #[must_use]
    pub fn from_policy(policy: &Value) -> Self {
        policy
            .get("rolling_correction")
            .and_then(|value| Self::parse(value).ok())
            .unwrap_or_default()
    }

    /// Returns the canonical JSON representation stored in session policy.
    #[must_use]
    pub fn to_json(&self) -> Value {
        if !self.enabled {
            return json!({"enabled": false});
        }
        match self.mode.as_ref() {
            Some(CorrectionMode::WindowLifetime {
                window_lifetime_seconds,
            }) => json!({
                "enabled": true,
                "mode": "window_lifetime",
                "window_lifetime_seconds": window_lifetime_seconds,
            }),
            Some(CorrectionMode::TurnCount { turn_count }) => json!({
                "enabled": true,
                "mode": "turn_count",
                "turn_count": turn_count,
            }),
            None => json!({"enabled": false}),
        }
    }
}

/// The edit operation encoded by a correction span.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CorrectionKind {
    /// Replace one or more words with new text.
    Replace,
    /// Insert new text at a word position.
    Insert,
    /// Delete one or more words.
    Delete,
}

/// A correction span anchored to a stable utterance and optional word IDs.
///
/// `from_word_index` is inclusive and `to_word_index` is exclusive for replace and
/// delete spans. Insert spans have `from_word_index == to_word_index` and insert
/// before the word at that index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CorrectionSpan {
    /// Stable utterance identifier in the provisional transcript.
    pub utterance_id: Uuid,
    /// Stable identifier of the first affected word, when available.
    #[serde(default)]
    pub from_word_id: Option<Uuid>,
    /// Stable identifier of the last affected word, when available.
    #[serde(default)]
    pub to_word_id: Option<Uuid>,
    /// Inclusive starting word index within the utterance.
    pub from_word_index: usize,
    /// Exclusive ending word index within the utterance.
    pub to_word_index: usize,
    /// Start timestamp of the affected words in milliseconds.
    pub from_ms: u64,
    /// End timestamp of the affected words in milliseconds.
    pub to_ms: u64,
    /// Fast-tier text being replaced or removed.
    #[serde(default)]
    #[schema(required = false)]
    pub old_text: String,
    /// Corrected text; empty for delete spans.
    pub text: String,
    /// Kind of correction.
    pub kind: CorrectionKind,
}

/// A time range covered by one correction pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CorrectionRange {
    /// Inclusive start offset in milliseconds.
    pub start_ms: u64,
    /// Exclusive end offset in milliseconds.
    pub end_ms: u64,
}

/// Durable correction payload attached to a recording event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CorrectionEvent {
    /// Identifier of the correction window that produced this event.
    pub window_id: Uuid,
    /// Session owning the transcript.
    #[schema(value_type = Uuid)]
    pub session_id: SessionId,
    /// Audio range covered by the correction pass.
    pub window: CorrectionRange,
    /// Spans to apply to the provisional transcript.
    pub spans: Vec<CorrectionSpan>,
}
