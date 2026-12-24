//! Shared types for ASR results and responses.

use serde::{Deserialize, Serialize};

/// A single recognized token with time boundaries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenInfo {
    /// Token text.
    pub text: String,
    /// Confidence score (1.0 for greedy search; sherpa-onnx does not expose per-token scores).
    pub confidence: f64,
    /// Start time in seconds.
    pub start: f64,
    /// End time in seconds.
    pub end: f64,
}

/// Result of running the ASR engine on an audio segment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AsrResult {
    /// Full transcript text.
    pub text: String,
    /// Per-token details.
    pub tokens: Vec<TokenInfo>,
    /// Detected or requested language code.
    pub language: String,
}

/// Response body returned by `POST /asr`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscribeResponse {
    /// Full transcript text.
    pub text: String,
    /// Per-token details.
    pub tokens: Vec<TokenInfo>,
    /// Detected or requested language code.
    pub language: String,
}
