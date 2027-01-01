//! Captures model output while the production pipeline runs.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use sap_domain::{FlagReason, Transcript, Word};
use sap_processing::{AudioInput, TranscribeError, TranscribePolicy, Transcriber};
use serde::{Deserialize, Serialize};

/// Saved utterance-level review metadata for flag comparison and threshold calibration.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CapturedUtterance {
    /// Recognized text for this utterance.
    #[serde(default)]
    pub text: String,
    /// Consensus agreement score, or `None` when unscored.
    #[serde(default)]
    pub agreement_score: Option<f64>,
    /// Single-model confidence score, or `None` when unscored.
    #[serde(default)]
    pub confidence_score: Option<f64>,
    /// Whether agreement or confidence fell below the review threshold.
    #[serde(default)]
    pub flagged_for_review: bool,
    /// Reasons the utterance was flagged.
    #[serde(default)]
    pub flag_reasons: Vec<FlagReason>,
    /// Utterance language when known.
    #[serde(default)]
    pub language: Option<String>,
}

/// Saved word-level hypothesis for one chunk or consensus output.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CapturedTranscript {
    /// Chunk index within the item, used to align models when re-voting.
    #[serde(default)]
    pub index: usize,
    /// Detected or requested language.
    #[serde(default)]
    pub language: Option<String>,
    /// Recognized text for this chunk.
    #[serde(default)]
    pub text: String,
    /// Word-level hypothesis with timing and confidence.
    #[serde(default)]
    pub words: Vec<Word>,
    /// Per-utterance agreement values when consensus scoring ran.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub qa_utterances: Vec<CapturedUtterance>,
}

impl CapturedTranscript {
    pub(crate) fn from_transcript(index: usize, transcript: &Transcript) -> Self {
        let text = transcript
            .utterances
            .iter()
            .map(|utterance| utterance.text.trim())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let mut words: Vec<Word> = transcript
            .utterances
            .iter()
            .flat_map(|utterance| utterance.words.iter().cloned())
            .collect();
        if words.is_empty() && !text.is_empty() {
            words = text
                .split_whitespace()
                .map(|word| Word {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 0,
                    text: word.to_owned(),
                    confidence: None,
                    estimated: true,
                })
                .collect();
        }
        let qa_utterances = if transcript.utterances.iter().any(|utterance| {
            utterance.agreement_score.is_some()
                || utterance.confidence_score.is_some()
                || utterance.flagged_for_review
        }) {
            transcript
                .utterances
                .iter()
                .map(|utterance| CapturedUtterance {
                    text: utterance.text.clone(),
                    agreement_score: utterance.agreement_score,
                    confidence_score: utterance.confidence_score,
                    flagged_for_review: utterance.flagged_for_review,
                    flag_reasons: utterance.flag_reasons.clone(),
                    language: utterance
                        .language
                        .clone()
                        .or_else(|| transcript.language.clone()),
                })
                .collect()
        } else {
            Vec::new()
        };
        Self {
            index,
            language: transcript.language.clone(),
            text,
            words,
            qa_utterances,
        }
    }
}

/// Saved output or failure for one system on one item.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SystemResult {
    /// Complete recognized text, or a partial transcript when an error occurred.
    pub transcript: Option<String>,
    /// Why this system failed, if it did.
    pub error: Option<String>,
    /// Saved chunk hypotheses used to re-vote with changed weights.
    #[serde(default)]
    pub chunks: Vec<CapturedTranscript>,
    /// Wall-clock latency spent producing this result, when measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    /// Duration of the item audio, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_ms: Option<u64>,
}

impl SystemResult {
    /// Whether the result is complete and usable for scoring.
    #[must_use]
    pub fn is_usable(&self) -> bool {
        self.error.is_none() && self.transcript.is_some()
    }

    /// Returns the first non-empty language reported by the model.
    #[must_use]
    pub fn detected_language(&self) -> Option<&str> {
        self.chunks.iter().find_map(|chunk| {
            chunk
                .language
                .as_deref()
                .map(str::trim)
                .filter(|language| !language.is_empty())
        })
    }
}

/// One diarization speaker turn captured for an item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedTurn {
    /// Turn start offset in milliseconds.
    pub start_ms: u64,
    /// Turn end offset in milliseconds.
    pub end_ms: u64,
    /// Speaker identifier within the recording.
    pub speaker: String,
}

/// Saved diarization output or failure for one item.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DiarizationResult {
    /// Speaker turns returned by the diarizer.
    #[serde(default)]
    pub turns: Vec<RecordedTurn>,
    /// Why this diarizer failed, if it did.
    #[serde(default)]
    pub error: Option<String>,
    /// Wall-clock latency spent producing this result, when measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    /// Duration of the item audio, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_ms: Option<u64>,
}

impl DiarizationResult {
    /// Whether the result completed without an error.
    #[must_use]
    pub fn is_usable(&self) -> bool {
        self.error.is_none()
    }
}

#[derive(Debug, Default)]
struct CaptureState {
    chunks: Vec<CapturedTranscript>,
    error: Option<String>,
    next_index: usize,
    latency: Option<Duration>,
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
        state.next_index = 0;
        state.latency = None;
    }

    fn success(&self, transcript: &Transcript) {
        let mut state = self.state.lock().expect("capture lock poisoned");
        let index = state.next_index;
        state.next_index += 1;
        state
            .chunks
            .push(CapturedTranscript::from_transcript(index, transcript));
    }

    fn failure(&self, message: &str) {
        let mut state = self.state.lock().expect("capture lock poisoned");
        state.next_index += 1;
        if state.error.is_none() {
            state.error = Some(message.to_owned());
        }
    }

    fn add_latency(&self, elapsed: Duration) {
        let mut state = self.state.lock().expect("capture lock poisoned");
        state.latency = Some(state.latency.unwrap_or_default() + elapsed);
    }

    pub(crate) fn result(&self) -> SystemResult {
        let state = self.state.lock().expect("capture lock poisoned");
        let transcript = (!state.chunks.is_empty()).then(|| {
            state
                .chunks
                .iter()
                .map(|chunk| chunk.text.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        });
        SystemResult {
            transcript,
            error: state.error.clone(),
            chunks: state.chunks.clone(),
            latency_ms: state
                .latency
                .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)),
            audio_ms: None,
        }
    }
}

/// Wraps a transcriber and retains each successful chunk's text and words.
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
        let started = Instant::now();
        let result = self.inner.transcribe(audio, policy).await;
        self.capture.add_latency(started.elapsed());
        match result {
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

    fn supported_languages(&self) -> Option<&'static [&'static str]> {
        self.inner.supported_languages()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_single_model_confidence_metadata() {
        let transcript: Transcript = serde_json::from_value(serde_json::json!({
            "status": "final",
            "language": "en",
            "utterances": [{
                "id": uuid::Uuid::nil(),
                "start_ms": 0,
                "end_ms": 1000,
                "text": "hello",
                "speaker": null,
                "words": [],
                "confidence_score": 0.42,
                "flagged_for_review": true,
                "flag_reasons": ["low_word_confidence"],
                "language": "en"
            }]
        }))
        .unwrap();
        let captured = CapturedTranscript::from_transcript(0, &transcript);
        assert_eq!(captured.qa_utterances.len(), 1);
        let utterance = &captured.qa_utterances[0];
        assert_eq!(utterance.confidence_score, Some(0.42));
        assert!(utterance.flagged_for_review);
        assert_eq!(utterance.flag_reasons, vec![FlagReason::LowWordConfidence]);
        assert_eq!(utterance.language.as_deref(), Some("en"));
        let encoded = serde_json::to_value(utterance).unwrap();
        assert_eq!(encoded["flag_reasons"][0], "low_word_confidence");
        assert_eq!(encoded["confidence_score"], 0.42);
    }
}
