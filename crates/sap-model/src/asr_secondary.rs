use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// The result of a secondary transcription request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SecondaryTranscriptResult {
    /// Full transcript text.
    pub text: String,
    /// Mean per-token confidence (derived client-side; the service returns no top-level confidence).
    pub confidence: f64,
    /// Language code returned by the service.
    pub language: String,
}

/// Client contract for the secondary (sherpa-onnx) ASR service.
#[async_trait]
pub trait AsrSecondaryClient: Send + Sync {
    /// Transcribe a raw WAV segment with an optional language hint.
    ///
    /// # Errors
    ///
    /// Returns a string error on transport failure, non-2xx status, or an
    /// unparseable response.
    async fn transcribe_segment(
        &self,
        audio_bytes: &[u8],
        language_hint: &str,
    ) -> Result<SecondaryTranscriptResult, String>;
}

/// HTTP client for the secondary ASR service (`POST /asr`).
pub struct HttpAsrSecondaryClient {
    client: reqwest::Client,
    base_url: String,
}

impl HttpAsrSecondaryClient {
    /// Build a client against `base_url`.
    #[must_use]
    pub fn new(base_url: String) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url,
        }
    }
}

/// A single token in the secondary ASR response.
#[derive(Debug, Deserialize)]
struct SecondaryToken {
    #[serde(default)]
    confidence: f64,
}

/// Response body returned by the secondary ASR service.
#[derive(Debug, Deserialize)]
struct SecondaryResponse {
    text: String,
    #[serde(default)]
    tokens: Vec<SecondaryToken>,
    language: String,
}

/// Compute the mean token confidence from the response tokens.
///
/// Returns `1.0` when there are no tokens.
fn mean_confidence(tokens: &[SecondaryToken]) -> f64 {
    if tokens.is_empty() {
        return 1.0;
    }
    let mut sum = 0.0;
    let mut count = 0.0_f64;
    for token in tokens {
        sum += token.confidence;
        count += 1.0;
    }
    sum / count
}

#[async_trait]
impl AsrSecondaryClient for HttpAsrSecondaryClient {
    async fn transcribe_segment(
        &self,
        audio_bytes: &[u8],
        language_hint: &str,
    ) -> Result<SecondaryTranscriptResult, String> {
        let url = format!("{}/asr", self.base_url);
        let resp = self
            .client
            .post(&url)
            .header("X-Language", language_hint)
            .body(audio_bytes.to_vec())
            .send()
            .await
            .map_err(|e| e.to_string())?;

        if !resp.status().is_success() {
            return Err(format!("asr-secondary returned {}", resp.status()));
        }

        let parsed: SecondaryResponse = resp.json().await.map_err(|e| e.to_string())?;
        let confidence = mean_confidence(&parsed.tokens);

        Ok(SecondaryTranscriptResult {
            text: parsed.text,
            confidence,
            language: parsed.language,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn secondary_success() {
        let server = MockServer::start().await;
        let body = serde_json::json!({
            "text": "hello",
            "tokens": [
                { "text": "hello", "confidence": 0.9, "start": 0.0, "end": 1.0 },
                { "text": " world", "confidence": 0.7, "start": 1.0, "end": 2.0 }
            ],
            "language": "en"
        });
        Mock::given(method("POST"))
            .and(path("/asr"))
            .and(header("X-Language", "en"))
            .and(|request: &wiremock::Request| request.body == b"audio")
            .respond_with(ResponseTemplate::new(200).set_body_json(&body))
            .mount(&server)
            .await;

        let client = HttpAsrSecondaryClient::new(server.uri());
        let result = client.transcribe_segment(b"audio", "en").await.unwrap();
        assert_eq!(result.text, "hello");
        assert_eq!(result.language, "en");
        assert!((result.confidence - 0.8).abs() < 1e-6);
    }
}
