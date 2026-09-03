//! Language identification (LID) for live transcription sessions.
//!
//! Detects the spoken language at the start of each conversation turn so the
//! model router can switch ASR models. Identification runs once per turn via
//! [`CachedLanguageIdentifier`]; the sherpa-onnx implementation is gated
//! behind the `sherpa` feature (off by default — sherpa-onnx-sys requires
//! native libs only present in the Docker build).
//!
//! # Confidence deviation
//!
//! sherpa-onnx's spoken language identification exposes only the detected
//! language code — there is no per-utterance confidence. [`LidResult`]
//! produced by [`SherpaLanguageIdentifier`] therefore carries the constant
//! confidence [`SHERPA_LID_CONFIDENCE`] (1.0); no per-utterance confidence is
//! fabricated. The `min_confidence` gate remains in place so behaviour is
//! correct if a confidence-bearing backend is introduced later.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// Confidence value reported by [`SherpaLanguageIdentifier`] for every
/// detected language, because sherpa-onnx does not expose one.
pub const SHERPA_LID_CONFIDENCE: f32 = 1.0;

/// Language detection outcome for one utterance.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LidResult {
    /// BCP-47-ish language code as reported by the backend, e.g. `en`.
    pub language_code: String,
    /// Backend confidence in `[0, 1]`; always [`SHERPA_LID_CONFIDENCE`] for
    /// sherpa-onnx (see module docs).
    pub confidence: f32,
}

/// Detects the spoken language of one utterance.
#[async_trait]
pub trait LanguageIdentifier: Send + Sync {
    /// Identify the language of `samples` at `sample_rate` Hz.
    ///
    /// Returns `None` when the model is unavailable, the audio is unusable,
    /// or the detection confidence falls below the configured threshold.
    async fn identify(&self, samples: &[f32], sample_rate: u32) -> Option<LidResult>;
}

/// sherpa-onnx (Whisper-based) spoken language identification.
///
/// sherpa-onnx's [`sherpa_onnx::SpokenLanguageIdentification`] is `Send` but
/// not `Sync`, so it is wrapped in `Arc<Mutex<_>>`; blocking model work runs
/// on the tokio blocking pool via `spawn_blocking`.
#[cfg(feature = "sherpa")]
pub struct SherpaLanguageIdentifier {
    lid: Arc<Mutex<sherpa_onnx::SpokenLanguageIdentification>>,
    min_confidence: f32,
}

#[cfg(feature = "sherpa")]
impl SherpaLanguageIdentifier {
    /// Load the Whisper encoder/decoder ONNX models from `encoder`/`decoder`.
    ///
    /// Returns `None` if sherpa-onnx cannot build the identifier (e.g. the
    /// model files are missing or invalid).
    #[must_use]
    pub fn from_paths(encoder: &str, decoder: &str, min_confidence: f32) -> Option<Self> {
        let config = sherpa_onnx::SpokenLanguageIdentificationConfig {
            whisper: sherpa_onnx::SpokenLanguageIdentificationWhisperConfig {
                encoder: Some(encoder.to_string()),
                decoder: Some(decoder.to_string()),
                tail_paddings: -1,
            },
            ..Default::default()
        };
        let lid = sherpa_onnx::SpokenLanguageIdentification::create(&config)?;
        Some(Self {
            lid: Arc::new(Mutex::new(lid)),
            min_confidence,
        })
    }
}

#[cfg(feature = "sherpa")]
#[async_trait]
impl LanguageIdentifier for SherpaLanguageIdentifier {
    async fn identify(&self, samples: &[f32], sample_rate: u32) -> Option<LidResult> {
        let lid = Arc::clone(&self.lid);
        let samples = samples.to_vec();
        let detected = tokio::task::spawn_blocking(move || {
            let rate = i32::try_from(sample_rate).ok()?;
            let lid = lid.lock().ok()?;
            let stream = lid.create_stream();
            stream.accept_waveform(rate, &samples);
            lid.compute(&stream).map(|result| LidResult {
                language_code: result.lang,
                confidence: SHERPA_LID_CONFIDENCE,
            })
        })
        .await
        .ok()??;

        (detected.confidence >= self.min_confidence).then_some(detected)
    }
}

/// Default for [`LidConfig::min_confidence`].
fn default_min_confidence() -> f32 {
    0.5
}

/// Default for [`LidConfig::sample_rate`].
fn default_lid_sample_rate() -> u32 {
    16_000
}

/// Deserialized LID configuration (live gateway config file).
#[derive(Debug, Clone, Deserialize)]
pub struct LidConfig {
    /// Path to the Whisper encoder ONNX model (empty disables LID).
    #[serde(default)]
    pub encoder_path: String,
    /// Path to the Whisper decoder ONNX model (empty disables LID).
    #[serde(default)]
    pub decoder_path: String,
    /// Detections below this confidence are dropped (`None` returned).
    #[serde(default = "default_min_confidence")]
    pub min_confidence: f32,
    /// Sample rate (Hz) of the audio handed to [`LanguageIdentifier::identify`].
    #[serde(default = "default_lid_sample_rate")]
    pub sample_rate: u32,
}

impl Default for LidConfig {
    fn default() -> Self {
        Self {
            encoder_path: String::new(),
            decoder_path: String::new(),
            min_confidence: default_min_confidence(),
            sample_rate: default_lid_sample_rate(),
        }
    }
}

/// Caches the LID verdict for the duration of one conversation turn.
///
/// Wraps any [`LanguageIdentifier`]: the first [`LanguageIdentifier::identify`]
/// call after [`Self::new_turn`] delegates to `inner` and stores a `Some`
/// result; repeated calls within the same turn return the cached value without
/// invoking `inner`. `None` results are not cached (the next call in the same
/// turn retries `inner`), because the empty cache state and a `None` verdict
/// share the same representation. The cache layer never filters by confidence —
/// that gate lives inside [`SherpaLanguageIdentifier`], which is
/// model-dependent and not unit-testable without a model.
pub struct CachedLanguageIdentifier {
    inner: Arc<dyn LanguageIdentifier>,
    cached: Mutex<Option<LidResult>>,
    turn: Mutex<u64>,
}

impl CachedLanguageIdentifier {
    /// Wrap `inner` with per-turn caching; the cache starts empty.
    #[must_use]
    pub fn new(inner: Arc<dyn LanguageIdentifier>) -> Self {
        Self {
            inner,
            cached: Mutex::new(None),
            turn: Mutex::new(0),
        }
    }

    /// Start a new turn: bump the turn counter and clear the cached verdict.
    pub fn new_turn(&self) {
        if let Ok(mut turn) = self.turn.lock() {
            *turn = turn.wrapping_add(1);
        }
        if let Ok(mut cached) = self.cached.lock() {
            *cached = None;
        }
    }
}

#[async_trait]
impl LanguageIdentifier for CachedLanguageIdentifier {
    async fn identify(&self, samples: &[f32], sample_rate: u32) -> Option<LidResult> {
        if let Ok(cached) = self.cached.lock()
            && let Some(hit) = cached.as_ref()
        {
            return Some(hit.clone());
        }

        let result = self.inner.identify(samples, sample_rate).await;
        if result.is_some()
            && let Ok(mut cached) = self.cached.lock()
        {
            *cached = result.clone();
        }
        result
    }
}
