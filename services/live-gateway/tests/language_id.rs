//! Tests for the language identification caching layer.
//!
//! Uses a mock [`LanguageIdentifier`] only — no sherpa-onnx types (the
//! `sherpa` feature stays off locally; the sherpa implementation needs
//! native libs + model files).

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use live_gateway::language_id::{CachedLanguageIdentifier, LanguageIdentifier, LidResult};

/// Pre-programmed [`LanguageIdentifier`] counting invocations and recording
/// the last received `sample_rate`.
struct MockLanguageIdentifier {
    result: Mutex<Option<LidResult>>,
    calls: AtomicUsize,
    last_sample_rate: Mutex<Option<u32>>,
}

impl MockLanguageIdentifier {
    fn new(result: Option<LidResult>) -> Self {
        Self {
            result: Mutex::new(result),
            calls: AtomicUsize::new(0),
            last_sample_rate: Mutex::new(None),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn last_sample_rate(&self) -> Option<u32> {
        *self.last_sample_rate.lock().unwrap()
    }
}

#[async_trait]
impl LanguageIdentifier for MockLanguageIdentifier {
    async fn identify(&self, _samples: &[f32], sample_rate: u32) -> Option<LidResult> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.last_sample_rate.lock().unwrap() = Some(sample_rate);
        self.result.lock().unwrap().clone()
    }
}

#[tokio::test]
async fn test_lid_high_confidence_returns_result() {
    // Given: a mock that detects English at 0.95 confidence.
    let expected = LidResult {
        language_code: "en".to_string(),
        confidence: 0.95,
    };
    let mock = Arc::new(MockLanguageIdentifier::new(Some(expected.clone())));
    let cached = CachedLanguageIdentifier::new(mock);

    // When: identify runs.
    let got = cached.identify(&[0.0; 16], 16_000).await;

    // Then: the result comes back unchanged.
    assert_eq!(got, Some(expected));
}

#[tokio::test]
async fn test_lid_low_confidence_passes_through() {
    // Given: a mock returning a low-confidence (0.3) result. The cache layer
    // must NOT filter by confidence — that gate lives inside
    // SherpaLanguageIdentifier (model-dependent, not unit-testable here).
    let expected = LidResult {
        language_code: "en".to_string(),
        confidence: 0.3,
    };
    let mock = Arc::new(MockLanguageIdentifier::new(Some(expected.clone())));
    let cached = CachedLanguageIdentifier::new(mock);

    // When: identify runs.
    let got = cached.identify(&[0.0; 16], 16_000).await;

    // Then: the same low-confidence value is returned.
    assert_eq!(got, Some(expected));
}

#[tokio::test]
async fn test_lid_model_unavailable_returns_none() {
    // Given: a mock simulating an unavailable model.
    let mock = Arc::new(MockLanguageIdentifier::new(None));
    let cached = CachedLanguageIdentifier::new(mock);

    // When: identify runs.
    let got = cached.identify(&[0.0; 16], 16_000).await;

    // Then: the None propagates.
    assert_eq!(got, None);
}

#[tokio::test]
async fn test_lid_result_cached_per_turn() {
    // Given: a mock counting invocations.
    let mock = Arc::new(MockLanguageIdentifier::new(Some(LidResult {
        language_code: "en".to_string(),
        confidence: 0.95,
    })));
    let cached = CachedLanguageIdentifier::new(mock.clone());

    // When: identify runs twice without new_turn.
    let first = cached.identify(&[0.0; 16], 16_000).await;
    let second = cached.identify(&[0.0; 16], 16_000).await;

    // Then: the inner identifier ran exactly once and both calls agree.
    assert_eq!(mock.calls(), 1);
    assert_eq!(first, second);
}

#[tokio::test]
async fn test_lid_called_only_at_turn_start() {
    // Given: a cached verdict from the previous turn.
    let mock = Arc::new(MockLanguageIdentifier::new(Some(LidResult {
        language_code: "en".to_string(),
        confidence: 0.95,
    })));
    let cached = CachedLanguageIdentifier::new(mock.clone());
    let _ = cached.identify(&[0.0; 16], 16_000).await;
    assert_eq!(mock.calls(), 1);

    // When: a new turn starts and identify runs again.
    cached.new_turn();
    let _ = cached.identify(&[0.0; 16], 16_000).await;

    // Then: the inner identifier was invoked once per turn.
    assert_eq!(mock.calls(), 2);
}

#[tokio::test]
async fn test_cached_identifier_forwards_sample_rate() {
    // Given: a mock recording the sample rate it receives.
    let mock = Arc::new(MockLanguageIdentifier::new(Some(LidResult {
        language_code: "en".to_string(),
        confidence: 0.95,
    })));
    let cached = CachedLanguageIdentifier::new(mock.clone());

    // When: identify runs at 16 kHz.
    let _ = cached.identify(&[0.0; 16], 16_000).await;

    // Then: the inner identifier received the sample_rate argument.
    assert_eq!(mock.last_sample_rate(), Some(16_000));
}
