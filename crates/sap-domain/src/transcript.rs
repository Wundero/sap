//! Canonical transcript values shared by live, asynchronous, and agent processing.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::KeytermMatch;

/// Whether a transcript is still a live estimate or an authoritative result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = TranscriptWord)]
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
    #[schema(required = true)]
    pub confidence: Option<f32>,
    /// Whether the time range was estimated rather than reported by the model.
    #[serde(default)]
    pub estimated: bool,
}

/// How a speaker is identified in a transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = TranscriptSpeaker)]
pub struct Speaker {
    /// Cluster or identity label, stable within this transcript.
    pub id: String,
    /// Optional caller-owned external identity resolved from snippets.
    #[schema(required = true)]
    pub external_id: Option<String>,
    /// Optional display name resolved from a known speaker.
    #[schema(required = true)]
    pub name: Option<String>,
}

/// A run of words where consensus models disagreed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = TranscriptContestedSpan)]
pub struct ContestedSpan {
    /// First word index in the utterance, inclusive.
    pub start_word: usize,
    /// Last word index in the utterance, inclusive.
    pub end_word: usize,
    /// Start offset of the span in milliseconds.
    pub start_ms: u64,
    /// End offset of the span in milliseconds.
    pub end_ms: u64,
    /// Text of the contested words.
    pub text: String,
    /// Mean vote margin across the span, below `0.6`.
    pub margin: f64,
}

/// One contiguous spoken unit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = TranscriptUtterance)]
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
    #[schema(required = true)]
    pub speaker: Option<Speaker>,
    /// Words belonging to this unit.
    pub words: Vec<Word>,
    /// Consensus agreement score in `[0.0, 1.0]`, or `None` when unscored.
    #[serde(default)]
    #[schema(required = true)]
    pub agreement_score: Option<f64>,
    /// Whether agreement fell below the review threshold.
    #[serde(default)]
    #[schema(required = true)]
    pub flagged_for_review: bool,
    /// Contested word runs detected by multi-model consensus.
    #[serde(default)]
    #[schema(required = true)]
    pub contested_spans: Vec<ContestedSpan>,
    /// Keyterm matches detected in this unit's text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schema(required = false)]
    pub keyterms: Vec<KeytermMatch>,
}

/// The processing stage a model contributed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModelPurpose {
    /// Automatic speech recognition.
    Asr,
    /// Speaker diarization.
    Diarization,
    /// Speaker embedding.
    Embedding,
}

/// Outcome of one model for a transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModelStatus {
    /// Produced output used in the transcript.
    Succeeded,
    /// Failed and was omitted or degraded consensus.
    Failed,
    /// Was not invoked or contributed no output.
    Skipped,
}

/// Provenance for one model involved in producing a transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ModelProvenance {
    /// Model identifier, such as the service or model family name.
    pub model: String,
    /// Model version or revision.
    pub version: String,
    /// Processing stage the model served.
    pub purpose: ModelPurpose,
    /// Whether the model succeeded, failed, or was skipped.
    pub status: ModelStatus,
    /// Failure or skip reason when the model did not succeed.
    #[schema(required = true)]
    pub error: Option<String>,
    /// Optional model manifest identifier when a model registry is configured.
    #[schema(required = true)]
    pub manifest_id: Option<String>,
}

/// A complete transcript for an audio object or session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Transcript {
    /// Lifecycle of this result.
    #[schema(inline)]
    pub status: TranscriptStatus,
    /// Detected or requested language.
    #[schema(required = true)]
    pub language: Option<String>,
    /// Ordered spoken units.
    pub utterances: Vec<Utterance>,
    /// Models that produced, failed, or were skipped for this result.
    #[serde(default)]
    #[schema(required = true)]
    pub model_provenance: Vec<ModelProvenance>,
    /// Speaker or user identifiers whose reference snippets were missing or undecodable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schema(required = false)]
    pub skipped_speaker_ids: Vec<String>,
    /// Non-fatal processing notes, such as models that ignored biasing options.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schema(required = false)]
    pub warnings: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_transcript_without_provenance_deserializes() {
        let transcript: Transcript = serde_json::from_value(serde_json::json!({
            "status": "final",
            "language": "en",
            "utterances": []
        }))
        .unwrap();
        assert!(transcript.model_provenance.is_empty());
    }

    #[test]
    fn model_provenance_round_trips() {
        let transcript = Transcript {
            status: TranscriptStatus::Provisional,
            language: Some("en".into()),
            utterances: Vec::new(),
            model_provenance: vec![ModelProvenance {
                model: "qwen3-asr".into(),
                version: "1.7b".into(),
                purpose: ModelPurpose::Asr,
                status: ModelStatus::Succeeded,
                error: None,
                manifest_id: Some("qwen3-asr-1.7b".into()),
            }],
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
        };
        let value = serde_json::to_value(&transcript).unwrap();
        assert_eq!(value["model_provenance"][0]["purpose"], "asr");
        assert_eq!(value["model_provenance"][0]["status"], "succeeded");
        assert_eq!(
            value["model_provenance"][0]["manifest_id"],
            "qwen3-asr-1.7b"
        );
        assert_eq!(
            serde_json::from_value::<Transcript>(value).unwrap(),
            transcript
        );
    }
}
