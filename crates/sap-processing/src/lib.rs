//! Shared speech processing operations used by live and asynchronous callers.

use std::io::Cursor;

use async_trait::async_trait;
use sap_domain::{Transcript, TranscriptStatus, Utterance, Word};
use serde::{Deserialize, Serialize};

/// Caller-selected processing options.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TranscribePolicy {
    /// Requested or expected language code.
    pub language: Option<String>,
}

/// Audio input for a processing operation.
pub struct AudioInput<'a> {
    /// Encoded audio bytes.
    pub bytes: &'a [u8],
    /// Media type of the encoded bytes.
    pub media_type: &'a str,
}

/// A speech recognition implementation.
#[async_trait]
#[allow(clippy::double_must_use)]
pub trait Transcriber: Send + Sync {
    /// Produces a final transcript for the supplied audio.
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError>;
}

/// A transcription failure that a worker may retry.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct TranscribeError(pub String);

impl TranscribeError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// Client for the existing sherpa-onnx secondary ASR HTTP service.
pub struct SecondaryHttpTranscriber {
    client: reqwest::Client,
    base_url: String,
}

impl SecondaryHttpTranscriber {
    /// Creates a client targeting the service's `/asr` endpoint.
    #[must_use]
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
        }
    }
}

#[derive(Deserialize)]
struct Response {
    text: String,
    #[serde(default)]
    tokens: Vec<Token>,
    #[serde(default)]
    language: String,
}

#[derive(Deserialize)]
struct Token {
    #[serde(default)]
    text: String,
    #[serde(default)]
    confidence: f64,
    #[serde(default)]
    start: f64,
    #[serde(default)]
    end: f64,
}

#[async_trait]
impl Transcriber for SecondaryHttpTranscriber {
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        let response = self
            .client
            .post(format!("{}/asr", self.base_url))
            .header("X-Language", policy.language.as_deref().unwrap_or("auto"))
            .body(audio.bytes.to_vec())
            .send()
            .await
            .map_err(|error| TranscribeError::new(format!("ASR request failed: {error}")))?;
        if !response.status().is_success() {
            return Err(TranscribeError::new(format!(
                "ASR service returned {}",
                response.status()
            )));
        }
        let parsed: Response = response
            .json()
            .await
            .map_err(|error| TranscribeError::new(format!("invalid ASR response: {error}")))?;

        let words: Vec<Word> = parsed
            .tokens
            .iter()
            .map(|token| Word {
                start_ms: seconds_to_ms(token.start),
                end_ms: seconds_to_ms(token.end),
                text: token.text.clone(),
                confidence: Some(token.confidence as f32),
            })
            .collect();
        let end_ms = wav_duration_ms(audio.bytes)
            .or_else(|| words.iter().map(|word| word.end_ms).max())
            .unwrap_or(0);
        let language = (!parsed.language.is_empty()).then_some(parsed.language);
        Ok(Transcript {
            status: TranscriptStatus::Final,
            language,
            utterances: vec![Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms,
                text: parsed.text,
                speaker: None,
                words,
            }],
        })
    }
}

fn seconds_to_ms(seconds: f64) -> u64 {
    if !seconds.is_finite() || seconds <= 0.0 {
        return 0;
    }
    (seconds * 1000.0).round() as u64
}

fn wav_duration_ms(bytes: &[u8]) -> Option<u64> {
    let reader = hound::WavReader::new(Cursor::new(bytes)).ok()?;
    let spec = reader.spec();
    let frames = u64::from(reader.duration());
    let sample_rate = u64::from(spec.sample_rate);
    if sample_rate == 0 || spec.channels == 0 {
        return None;
    }
    Some(frames * 1000 / sample_rate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn maps_secondary_response_to_final_transcript() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/asr"))
            .and(header("X-Language", "en"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "text": "hello world",
                "language": "en",
                "tokens": [
                    {"text": "hello", "confidence": 0.9, "start": 0.1, "end": 0.5},
                    {"text": " world", "confidence": 0.8, "start": 0.5, "end": 0.9}
                ]
            })))
            .mount(&server)
            .await;

        let transcriber = SecondaryHttpTranscriber::new(server.uri());
        let result = transcriber
            .transcribe(
                AudioInput {
                    bytes: b"not wav",
                    media_type: "audio/wav",
                },
                &TranscribePolicy {
                    language: Some("en".into()),
                },
            )
            .await
            .unwrap();

        assert_eq!(result.status, TranscriptStatus::Final);
        assert_eq!(result.language.as_deref(), Some("en"));
        assert_eq!(result.utterances[0].text, "hello world");
        assert_eq!(result.utterances[0].end_ms, 900);
        assert_eq!(result.utterances[0].words.len(), 2);
    }
}
