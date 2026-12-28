//! Local end-to-end scenarios for the speech platform.
//!
//! These scenarios are ignored by default and are not run in CI. They exercise
//! the public API upload path, session assembly, worker transcription,
//! diarization and speaker matching. The fake-model scenario serves
//! deterministic engines behind the real ONNX service HTTP handlers so body
//! limits and audio formats are checked without a GPU.

pub mod fixture;
mod models;
mod scenario;

pub use fixture::{
    DEFAULT_DURATION_SECONDS, GeneratedSession, SpeechSegment, Voice, dialogue_segments,
    generate_session,
};
pub use scenario::{
    SessionReport, run_fake_long_session, run_real_long_session_from_env, validate_report,
    verify_fake_long_session,
};
