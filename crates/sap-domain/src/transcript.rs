//! Canonical transcript values shared by live, asynchronous, and agent processing.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::KeytermMatch;

/// Whether a transcript is still a live estimate or an authoritative result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptStatus {
    /// Produced from partial context and subject to replacement.
    Provisional,
    /// Produced by the final processing pass.
    Final,
    /// Was provisional and has been replaced by a newer result.
    Superseded,
}

impl TranscriptStatus {
    /// Returns the value stored in Postgres.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Provisional => "provisional",
            Self::Final => "final",
            Self::Superseded => "superseded",
        }
    }
}

/// A recognized word with its time range.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Word {
    /// Stable identifier used to reference this word in corrections.
    #[serde(default)]
    pub id: Uuid,
    /// Start offset in milliseconds from the start of the audio object.
    pub start_ms: u64,
    /// End offset in milliseconds.
    pub end_ms: u64,
    /// Recognized text, including leading whitespace when supplied by the model.
    pub text: String,
    /// Optional model confidence.
    pub confidence: Option<f32>,
    /// Whether the time range was estimated rather than reported by the model.
    #[serde(default)]
    pub estimated: bool,
}

/// How a speaker is identified in a transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Speaker {
    /// Cluster or identity label, stable within this transcript.
    pub id: String,
    /// Optional caller-owned external identity resolved from snippets.
    pub external_id: Option<String>,
    /// Optional display name resolved from a known speaker.
    pub name: Option<String>,
}

/// One contiguous spoken unit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Utterance {
    /// Stable identifier used to revise this unit without replacing the transcript.
    pub id: Uuid,
    /// Start offset in milliseconds.
    pub start_ms: u64,
    /// End offset in milliseconds.
    pub end_ms: u64,
    /// Transcript text for this unit.
    pub text: String,
    /// Speaker assigned to this unit, when known.
    pub speaker: Option<Speaker>,
    /// Words belonging to this unit.
    pub words: Vec<Word>,
    /// Keyterm matches detected in this unit's text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keyterms: Vec<KeytermMatch>,
}

/// A complete transcript for an audio object or session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Transcript {
    /// Lifecycle of this result.
    pub status: TranscriptStatus,
    /// Detected or requested language.
    pub language: Option<String>,
    /// Ordered spoken units.
    pub utterances: Vec<Utterance>,
    /// Non-fatal processing notes, such as models that ignored biasing options.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}
