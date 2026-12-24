//! ASR engine trait and implementations.

use async_trait::async_trait;
use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig, OfflineRecognizerResult};
use tokio::sync::{mpsc, oneshot};

use super::types::{AsrResult, TokenInfo};

/// Abstraction over an offline ASR engine.
#[async_trait]
#[allow(clippy::double_must_use)]
pub trait AsrEngine: Send + Sync {
    /// Recognize speech in `samples` at `sample_rate` Hz, using `language` as a hint.
    async fn recognize(
        &self,
        samples: &[f32],
        sample_rate: i32,
        language: &str,
    ) -> Result<AsrResult, String>;
}

/// Internal request sent to the recognizer worker thread.
struct RecognitionRequest {
    samples: Vec<f32>,
    sample_rate: i32,
    language: String,
    response_tx: oneshot::Sender<Result<AsrResult, String>>,
}

/// ASR engine backed by sherpa-onnx.
///
/// The `OfflineRecognizer` type is not `Send`/`Sync` because it wraps a raw C
/// pointer. To share the engine across Axum's multi-threaded runtime while
/// keeping the recognizer on a single thread, this struct owns only an async
/// channel to a dedicated worker thread that actually holds the recognizer.
#[derive(Clone)]
pub struct SherpaAsrEngine {
    sender: mpsc::Sender<RecognitionRequest>,
}

impl SherpaAsrEngine {
    /// Create a new engine from a sherpa-onnx recognizer config.
    ///
    /// # Errors
    ///
    /// Returns an error if the recognizer cannot be initialized.
    pub fn create(config: OfflineRecognizerConfig) -> Result<Self, String> {
        let (sender, mut receiver) = mpsc::channel::<RecognitionRequest>(32);
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();

        std::thread::spawn(move || {
            let Some(recognizer) = OfflineRecognizer::create(&config) else {
                let _ = ready_tx.send(Err(
                    "failed to create sherpa-onnx offline recognizer".to_string()
                ));
                return;
            };

            let _ = ready_tx.send(Ok(()));

            while let Some(request) = receiver.blocking_recv() {
                let result = Self::run_recognition(&recognizer, &request);
                let _ = request.response_tx.send(result);
            }
        });

        ready_rx
            .recv()
            .map_err(|_| "recognizer worker thread panicked during startup".to_string())??;

        Ok(Self { sender })
    }

    fn run_recognition(
        recognizer: &OfflineRecognizer,
        request: &RecognitionRequest,
    ) -> Result<AsrResult, String> {
        let stream = recognizer.create_stream();
        stream.accept_waveform(request.sample_rate, &request.samples);
        recognizer.decode(&stream);
        let result = stream
            .get_result()
            .ok_or_else(|| "failed to get recognition result".to_string())?;
        Ok(map_result(result, &request.language))
    }
}

#[async_trait]
impl AsrEngine for SherpaAsrEngine {
    async fn recognize(
        &self,
        samples: &[f32],
        sample_rate: i32,
        language: &str,
    ) -> Result<AsrResult, String> {
        let (response_tx, response_rx) = oneshot::channel();
        let request = RecognitionRequest {
            samples: samples.to_vec(),
            sample_rate,
            language: language.to_string(),
            response_tx,
        };

        self.sender
            .send(request)
            .await
            .map_err(|_| "recognizer worker is no longer running".to_string())?;

        response_rx
            .await
            .map_err(|_| "recognizer result channel closed".to_string())?
    }
}

fn token_confidence(log_probs: &[f32], index: usize) -> f64 {
    log_probs
        .get(index)
        .map_or(1.0, |value| value.clamp(-20.0, 0.0).exp().into())
}

/// Map a sherpa-onnx result into the service-level `AsrResult`.
fn map_result(result: OfflineRecognizerResult, language: &str) -> AsrResult {
    let detected = result.lang.trim();
    let output_language = if detected.is_empty() {
        language.to_owned()
    } else {
        detected.to_owned()
    };
    let tokens = match (&result.tokens, &result.timestamps, &result.durations) {
        (tokens, Some(timestamps), Some(durations)) => tokens
            .iter()
            .enumerate()
            .map(|(index, text)| {
                let start = f64::from(*timestamps.get(index).unwrap_or(&0.0));
                let duration = f64::from(*durations.get(index).unwrap_or(&0.0));
                TokenInfo {
                    text: text.clone(),
                    confidence: token_confidence(&result.ys_log_probs, index),
                    start,
                    end: start + duration,
                }
            })
            .collect(),
        (tokens, _, _) => tokens
            .iter()
            .enumerate()
            .map(|(index, text)| TokenInfo {
                text: text.clone(),
                confidence: token_confidence(&result.ys_log_probs, index),
                start: 0.0,
                end: 0.0,
            })
            .collect(),
    };

    AsrResult {
        text: result.text,
        tokens,
        language: output_language,
    }
}

/// Mock ASR engine for unit tests.
#[cfg(test)]
pub struct MockAsrEngine {
    result: Result<AsrResult, String>,
}

#[cfg(test)]
impl MockAsrEngine {
    /// Create a mock that always returns `result`.
    #[must_use]
    pub fn new(result: Result<AsrResult, String>) -> Self {
        Self { result }
    }
}

#[cfg(test)]
#[async_trait]
impl AsrEngine for MockAsrEngine {
    async fn recognize(
        &self,
        _samples: &[f32],
        _sample_rate: i32,
        language: &str,
    ) -> Result<AsrResult, String> {
        match &self.result {
            Ok(result) => Ok(AsrResult {
                text: result.text.clone(),
                tokens: result.tokens.clone(),
                language: language.to_string(),
            }),
            Err(err) => Err(err.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(lang: &str) -> OfflineRecognizerResult {
        OfflineRecognizerResult {
            text: "bonjour".into(),
            tokens: Vec::new(),
            timestamps: None,
            durations: None,
            lang: lang.into(),
            lang_probs: Vec::new(),
            ys_log_probs: Vec::new(),
        }
    }

    #[test]
    fn map_result_prefers_detected_language() {
        let mapped = map_result(result("fr"), "auto");
        assert_eq!(mapped.language, "fr");
    }

    #[test]
    fn map_result_falls_back_to_requested_language() {
        let mapped = map_result(result(""), "en");
        assert_eq!(mapped.language, "en");
    }
}
