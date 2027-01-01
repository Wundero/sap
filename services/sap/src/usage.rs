//! Shared helpers for durable usage-ledger instrumentation.

use sap_domain::Transcript;

/// Estimates audio seconds from encoded byte size when no measured duration is available.
///
/// PCM/WAV is estimated at 32 kB/s (16 kHz mono 16-bit), other compressed audio at
/// 4 kB/s. Callers must mark records using this helper as `Estimated`.
#[must_use]
pub(crate) fn estimate_audio_seconds(bytes: u64, media_type: &str) -> f64 {
    let bytes_per_second = if media_type.contains("wav") || media_type.contains("pcm") {
        32_000_u64
    } else {
        4_000_u64
    };
    bytes as f64 / bytes_per_second as f64
}

/// Extracts the primary ASR model identity from transcript provenance.
#[must_use]
pub(crate) fn transcript_model(transcript: &Transcript) -> (Option<String>, Option<String>) {
    transcript
        .model_provenance
        .iter()
        .find(|entry| entry.purpose == sap_domain::ModelPurpose::Asr)
        .or_else(|| transcript.model_provenance.first())
        .map_or((None, None), |entry| {
            (Some(entry.model.clone()), Some(entry.version.clone()))
        })
}

/// Extracts a model identity from a transcriber.
#[must_use]
pub(crate) fn transcriber_model(
    transcriber: &dyn sap_processing::Transcriber,
) -> (Option<String>, Option<String>) {
    transcriber
        .models()
        .into_iter()
        .next()
        .map_or((None, None), |model| {
            (Some(model.model), Some(model.version))
        })
}
