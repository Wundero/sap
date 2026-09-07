//! Speaker enrollment data types shared by the speaker-label worker.

use uuid::Uuid;

/// Output dimension of the 3D-Speaker speaker embedding model
/// (`3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx`, ERes2Net
/// base). Must match the `speaker_samples.embedding vector(N)` column width
/// and the `EMBEDDING_MODEL_PATH` model used at deploy time.
pub const SPEAKER_EMBEDDING_DIM: usize = 192;

/// An enrolled speaker together with all stored reference samples.
#[derive(Debug, Clone, PartialEq)]
pub struct EnrolledSpeaker {
    /// Enrollment-store primary key.
    pub speaker_id: Uuid,
    /// Caller-supplied stable user identifier.
    pub user_id: String,
    /// Human-readable label applied to matched clusters.
    pub display_name: String,
    /// Ordered candidate names for this speaker (e.g. `["Dr. Smith", "Alex
    /// Smith"]`), used for in-transcript name replacement. Empty when no
    /// candidate names were supplied at enrollment.
    pub candidate_names: Vec<String>,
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
