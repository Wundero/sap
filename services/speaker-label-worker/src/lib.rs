//! Speaker-label worker library.
//!
//! Consumes `q:speaker-label` messages. For this phase the handler is a
//! no-op passthrough: with no [`SpeakerSource`] it clears speaker labels
//! and confidence (keeping the diarization `cluster_id`) and forwards the
//! job to `q:finalize` with the job's webhook URL.

pub mod handler;
