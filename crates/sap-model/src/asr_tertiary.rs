use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// A single recognized token with confidence and time boundaries.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TertiaryToken {
    /// Token text.
    pub text: String,
    /// Confidence score.
    pub confidence: f64,
    /// Start time in seconds.
    pub start: f64,
    /// End time in seconds.
    pub end: f64,
}

/// The result of a tertiary transcription request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TertiaryTranscriptResult {
    /// Full transcript text.
    pub text: String,
    /// Per-token details.
    pub tokens: Vec<TertiaryToken>,
    /// Language code returned by the service.
    pub language: String,
}

/// Client contract for the tertiary (sherpa-onnx Parakeet-TDT) ASR service.
#[async_trait]
pub trait AsrTertiaryClient: Send + Sync {
    /// Transcribe a raw WAV segment with an optional language hint.
    ///
    /// # Errors
    ///
    /// Returns a string error on transport failure, timeout, non-2xx status,
    /// or an unparseable response.
    async fn transcribe_segment(
        &self,
        audio_bytes: &[u8],
        language_hint: &str,
    ) -> Result<TertiaryTranscriptResult, String>;
}

/// HTTP client for the tertiary ASR service (`POST /asr`).
pub struct SherpaOnnxTertiaryClient {
    client: reqwest::Client,
    base_url: String,
}

impl SherpaOnnxTertiaryClient {
    /// Build a client against `base_url` with a 30s request timeout.
    #[must_use]
    pub fn new(base_url: String) -> Self {
        Self {
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .expect("failed to build reqwest client"),
            base_url,
        }
    }

    /// Build a client against `base_url` with a caller-provided HTTP client.
    #[must_use]
    pub fn with_client(client: reqwest::Client, base_url: String) -> Self {
        Self { client, base_url }
    }
}

#[async_trait]
impl AsrTertiaryClient for SherpaOnnxTertiaryClient {
    async fn transcribe_segment(
        &self,
        audio_bytes: &[u8],
        language_hint: &str,
    ) -> Result<TertiaryTranscriptResult, String> {
        let url = format!("{}/asr", self.base_url);
        let resp = self
            .client
            .post(&url)
            .header("X-Language", language_hint)
            .header("Content-Type", "application/octet-stream")
            .body(audio_bytes.to_vec())
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    "tertiary: request timed out after 30s".to_string()
                } else {
                    "tertiary: service unavailable".to_string()
                }
            })?;

        let status = resp.status();
        if !status.is_success() {
            return if status.is_client_error() {
                Err(format!("tertiary: bad request: {}", status.as_u16()))
            } else {
                Err(format!("tertiary: server error: {}", status.as_u16()))
            };
        }

        resp.json::<TertiaryTranscriptResult>()
            .await
            .map_err(|_| "tertiary: invalid response format".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn test_tertiary_transcribe_success() {
        let server = MockServer::start().await;
        let body = serde_json::json!({
            "text": "hello world",
            "tokens": [
                { "text": "hello", "confidence": 0.95, "start": 0.0, "end": 0.5 },
                { "text": "world", "confidence": 0.8, "start": 0.5, "end": 1.0 }
            ],
            "language": "en"
        });
        Mock::given(method("POST"))
            .and(path("/asr"))
            .and(header("X-Language", "en"))
            .and(header("Content-Type", "application/octet-stream"))
            .and(|request: &wiremock::Request| request.body == b"audio")
            .respond_with(ResponseTemplate::new(200).set_body_json(&body))
            .mount(&server)
            .await;

        let client = SherpaOnnxTertiaryClient::new(server.uri());
        let result = client
            .transcribe_segment(b"audio", "en")
            .await
            .expect("transcribe should succeed");
        assert_eq!(result.text, "hello world");
        assert_eq!(result.language, "en");
        assert_eq!(result.tokens.len(), 2);
        assert_eq!(result.tokens[0].text, "hello");
        assert!((result.tokens[0].confidence - 0.95).abs() < 1e-6);
        assert!((result.tokens[0].end - 0.5).abs() < 1e-6);
    }

    #[tokio::test]
    async fn test_tertiary_transcribe_server_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/asr"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;

        let client = SherpaOnnxTertiaryClient::new(server.uri());
        let result = client.transcribe_segment(b"audio", "en").await;
        let err = result.expect_err("should error on 500");
        assert!(
            err.contains("server error"),
            "expected server error, got: {err}"
        );
    }

    #[tokio::test]
    async fn test_tertiary_transcribe_timeout() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/asr"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"text": "", "tokens": [], "language": "en"}))
                    .set_delay(Duration::from_millis(500)),
            )
            .mount(&server)
            .await;

        let client = SherpaOnnxTertiaryClient::with_client(
            reqwest::Client::builder()
                .timeout(Duration::from_millis(50))
                .build()
                .expect("build client"),
            server.uri(),
        );
        let result = client.transcribe_segment(b"audio", "en").await;
        let err = result.expect_err("should time out");
        assert!(err.contains("timed out"), "expected timed out, got: {err}");
    }

    #[tokio::test]
    async fn test_tertiary_transcribe_invalid_json() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/asr"))
            .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
            .mount(&server)
            .await;

        let client = SherpaOnnxTertiaryClient::new(server.uri());
        let result = client.transcribe_segment(b"audio", "en").await;
        let err = result.expect_err("should fail on invalid json");
        assert!(
            err.contains("invalid response format"),
            "expected invalid response format, got: {err}"
        );
    }

    #[tokio::test]
    async fn test_tertiary_transcribe_empty_audio() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/asr"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "text": "",
                "tokens": [],
                "language": "en"
            })))
            .mount(&server)
            .await;

        let client = SherpaOnnxTertiaryClient::new(server.uri());
        let result = client
            .transcribe_segment(b"", "en")
            .await
            .expect("empty audio should succeed");
        assert_eq!(result.text, "");
        assert!(result.tokens.is_empty());
        assert_eq!(result.language, "en");
    }
}
