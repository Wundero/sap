use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Unique identifier for a transcription job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct JobId(pub uuid::Uuid);

impl JobId {
    /// Create a new random JobId.
    #[must_use]
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4())
    }
}

impl Default for JobId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<uuid::Uuid> for JobId {
    fn from(id: uuid::Uuid) -> Self {
        Self(id)
    }
}

impl From<JobId> for uuid::Uuid {
    fn from(id: JobId) -> uuid::Uuid {
        id.0
    }
}

/// A speaker cluster identified during diarization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpeakerCluster {
    pub cluster_id: String,
    pub label: Option<String>,
    pub confidence: Option<f64>,
}

/// A hypothesis from a single model for a segment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hypothesis {
    pub model: String,
    pub text: String,
    pub confidence: f64,
}

/// Contested span as surfaced to API consumers — includes the actual text for
/// reviewer convenience.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContestedSpan {
    /// Start word index (0-based, relative to the segment's word list).
    #[serde(rename = "start_word")]
    pub start_word: usize,
    /// End word index (inclusive).
    #[serde(rename = "end_word")]
    pub end_word: usize,
    /// The actual text of the contested words, space-joined for display.
    pub text: String,
    /// Mean vote margin across this span (0.0 - 1.0, always < 0.6).
    pub margin: f64,
}

/// A transcribed time segment with speaker and language info.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    pub speaker: SpeakerCluster,
    pub language: String,
    pub text: String,
    pub confidence: f64,
    /// Signal-to-noise ratio in dB for the segment (diagnostic).
    #[serde(default)]
    pub snr: Option<f64>,
    pub escalated: bool,
    /// True when the secondary model was unavailable during escalation.
    #[serde(default)]
    pub escalation_failed: bool,
    pub agreement_score: Option<f64>,
    pub flagged_for_review: bool,
    pub hypotheses: Option<Vec<Hypothesis>>,
    /// Contested spans detected by 3-way ROVER QA. Present only for 3-way
    /// escalated segments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contested_spans: Option<Vec<ContestedSpan>>,
}

/// The complete transcription result for a job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptResult {
    pub job_id: JobId,
    pub segments: Vec<Segment>,
    pub dominant_language: Option<String>,
    pub duration_seconds: f64,
    pub completed_at: DateTime<Utc>,
}

/// A request to start a new transcription job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptionRequest {
    pub audio_path: String,
    pub num_speakers: Option<u32>,
    pub keyterms: Option<Vec<String>>,
    pub language: Option<String>,
    pub webhook_url: Option<String>,
    /// Number of surrounding segments to include when escalating.
    #[serde(default)]
    pub escalation_width: Option<u8>,
    /// Agreement-score threshold below which a segment is escalated.
    #[serde(default)]
    pub escalation_threshold: Option<f64>,
    /// Minimum signal-to-noise ratio in dB required for transcription.
    #[serde(default)]
    pub snr_threshold: Option<f64>,
    /// Agreement-score threshold below which a segment is flagged for QA
    /// review. Overrides the conservative default for this request only.
    #[serde(default)]
    pub qa_flag_threshold: Option<f64>,
}

/// The lifecycle status of a transcription job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum JobStatus {
    Pending,
    Preprocessing,
    Diarizing,
    Transcribing,
    Aligning,
    Escalating,
    Labeling,
    Finalizing,
    Completed,
    Failed,
}

impl JobStatus {
    /// Returns true if the job has reached a terminal state.
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed)
    }

    /// Returns true if the job is still in progress.
    #[must_use]
    pub fn is_active(self) -> bool {
        !self.is_terminal()
    }
}

impl fmt::Display for JobStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Pending => "pending",
            Self::Preprocessing => "preprocessing",
            Self::Diarizing => "diarizing",
            Self::Transcribing => "transcribing",
            Self::Aligning => "aligning",
            Self::Escalating => "escalating",
            Self::Labeling => "labeling",
            Self::Finalizing => "finalizing",
            Self::Completed => "completed",
            Self::Failed => "failed",
        };
        write!(f, "{s}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_roundtrip_full() {
        let segment = Segment {
            start: 1.5,
            end: 5.2,
            speaker: SpeakerCluster {
                cluster_id: "spk_1".into(),
                label: Some("Alice".into()),
                confidence: Some(0.95),
            },
            language: "en".into(),
            text: "Hello world".into(),
            confidence: 0.99,
            snr: Some(12.5),
            escalated: true,
            escalation_failed: true,
            agreement_score: Some(0.85),
            flagged_for_review: true,
            hypotheses: Some(vec![
                Hypothesis {
                    model: "whisper-large".into(),
                    text: "Hello world".into(),
                    confidence: 0.99,
                },
                Hypothesis {
                    model: "sherpa-onnx".into(),
                    text: "Hello world".into(),
                    confidence: 0.97,
                },
            ]),
            contested_spans: Some(vec![ContestedSpan {
                start_word: 0,
                end_word: 1,
                text: "Hello world".into(),
                margin: 0.45,
            }]),
        };
        let json = serde_json::to_string(&segment).expect("serialize segment");
        let back: Segment = serde_json::from_str(&json).expect("deserialize segment");
        assert_eq!(segment, back);
    }

    #[test]
    fn segment_roundtrip_minimal() {
        let segment = Segment {
            start: 0.0,
            end: 3.0,
            speaker: SpeakerCluster {
                cluster_id: "spk_0".into(),
                label: None,
                confidence: None,
            },
            language: "en".into(),
            text: "Hi".into(),
            confidence: 0.98,
            snr: None,
            escalated: false,
            escalation_failed: false,
            agreement_score: None,
            flagged_for_review: false,
            hypotheses: None,
            contested_spans: None,
        };
        let json = serde_json::to_string(&segment).expect("serialize segment");
        let back: Segment = serde_json::from_str(&json).expect("deserialize segment");
        assert_eq!(segment, back);
    }

    #[test]
    fn transcription_request_roundtrip() {
        let req = TranscriptionRequest {
            audio_path: "/tmp/test.wav".into(),
            num_speakers: Some(2),
            keyterms: Some(vec!["AGI".into(), "LLM".into()]),
            language: Some("en".into()),
            webhook_url: Some("https://example.com/hook".into()),
            escalation_width: Some(2),
            escalation_threshold: Some(0.15),
            snr_threshold: Some(8.0),
            qa_flag_threshold: Some(0.9),
        };
        let json = serde_json::to_string(&req).expect("serialize request");
        let back: TranscriptionRequest = serde_json::from_str(&json).expect("deserialize request");
        assert_eq!(req, back);
    }

    #[test]
    fn job_status_display_and_terminal() {
        assert!(JobStatus::Completed.is_terminal());
        assert!(JobStatus::Failed.is_terminal());
        assert!(!JobStatus::Pending.is_terminal());
        assert!(!JobStatus::Transcribing.is_terminal());

        assert_eq!(JobStatus::Pending.to_string(), "pending");
        assert_eq!(JobStatus::Diarizing.to_string(), "diarizing");
        assert_eq!(JobStatus::Completed.to_string(), "completed");
    }

    #[test]
    fn job_id_serde() {
        let id = JobId::new();
        let json = serde_json::to_string(&id).expect("serialize JobId");
        let back: JobId = serde_json::from_str(&json).expect("deserialize JobId");
        assert_eq!(uuid::Uuid::from(id), uuid::Uuid::from(back));
    }

    #[test]
    fn segment_serde_omits_null_contested_spans() {
        let segment = Segment {
            start: 0.0,
            end: 1.0,
            speaker: SpeakerCluster {
                cluster_id: "spk_0".into(),
                label: None,
                confidence: None,
            },
            language: "en".into(),
            text: "hi".into(),
            confidence: 0.9,
            snr: None,
            escalated: false,
            escalation_failed: false,
            agreement_score: None,
            flagged_for_review: false,
            hypotheses: None,
            contested_spans: None,
        };
        let json = serde_json::to_string(&segment).unwrap();
        assert!(!json.contains("contested_spans"));
    }
}
