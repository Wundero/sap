//! Speaker enrollment data types shared by the speaker-label worker.

use uuid::Uuid;

/// An enrolled speaker together with all stored reference samples.
#[derive(Debug, Clone, PartialEq)]
pub struct EnrolledSpeaker {
    /// Enrollment-store primary key.
    pub speaker_id: Uuid,
    /// Caller-supplied stable user identifier.
    pub user_id: String,
    /// Human-readable label applied to matched clusters.
    pub display_name: String,
    /// Stored reference embeddings for this speaker.
    pub samples: Vec<SpeakerSample>,
}

/// A single stored reference embedding for an enrolled speaker.
#[derive(Debug, Clone, PartialEq)]
pub struct SpeakerSample {
    /// Sample primary key.
    pub sample_id: Uuid,
    /// 3D-Speaker embedding vector.
    pub embedding: Vec<f32>,
    /// Path to the source audio this embedding was extracted from.
    pub audio_path: String,
    /// Cosine-similarity confidence recorded at enrollment time.
    pub confidence: f64,
}
