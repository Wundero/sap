//! Captures model output while the production pipeline runs.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use sap_domain::Transcript;
use sap_processing::{AudioInput, TranscribeError, TranscribePolicy, Transcriber};
use serde::{Deserialize, Serialize};

/// Saved output or failure for one system on one item.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemResult {
    /// Complete recognized text, or a partial transcript when an error occurred.
    pub transcript: Option<String>,
    /// Why this system failed, if it did.
    pub error: Option<String>,
}

impl SystemResult {
    /// Whether the result is complete and usable for scoring.
    #[must_use]
    pub fn is_usable(&self) -> bool {
        self.error.is_none() && self.transcript.is_some()
    }
}

#[derive(Debug, Default)]
struct CaptureState {
    chunks: Vec<String>,
    error: Option<String>,
}

/// Shared accumulator for one transcriber's calls.
#[derive(Debug, Clone, Default)]
pub(crate) struct Capture {
    state: Arc<Mutex<CaptureState>>,
}

impl Capture {
    pub(crate) fn clear(&self) {
        let mut state = self.state.lock().expect("capture lock poisoned");
        state.chunks.clear();
        state.error = None;
    }

    fn success(&self, transcript: &Transcript) {
        let text = transcript
            .utterances
            .iter()
            .map(|utterance| utterance.text.trim())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        self.state
            .lock()
            .expect("capture lock poisoned")
            .chunks
            .push(text);
    }

    fn failure(&self, message: &str) {
        let mut state = self.state.lock().expect("capture lock poisoned");
        if state.error.is_none() {
            state.error = Some(message.to_owned());
        }
    }

    pub(crate) fn result(&self) -> SystemResult {
        let state = self.state.lock().expect("capture lock poisoned");
        let transcript =
            (!state.chunks.is_empty() || state.error.is_none()).then(|| state.chunks.join(" "));
        SystemResult {
            transcript,
            error: state.error.clone(),
        }
    }
}

/// Wraps a transcriber and retains each successful chunk's text.
pub(crate) struct RecordingTranscriber {
    inner: Box<dyn Transcriber>,
    capture: Capture,
}

impl RecordingTranscriber {
    pub(crate) fn new(inner: Box<dyn Transcriber>, capture: Capture) -> Self {
        Self { inner, capture }
    }
}

#[async_trait]
impl Transcriber for RecordingTranscriber {
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        match self.inner.transcribe(audio, policy).await {
            Ok(transcript) => {
                self.capture.success(&transcript);
                Ok(transcript)
            }
            Err(error) => {
                self.capture.failure(&error.to_string());
                Err(error)
            }
        }
    }
}
