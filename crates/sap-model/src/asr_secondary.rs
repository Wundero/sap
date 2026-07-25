use async_trait::async_trait;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SecondaryTranscriptResult {
    pub text: String,
    pub confidence: f64,
    pub language: String,
}

#[async_trait]
pub trait AsrSecondaryClient: Send + Sync {
    async fn transcribe_segment(
        &self,
        audio_bytes: &[u8],
        language_hint: &str,
    ) -> Result<SecondaryTranscriptResult, String>;
}

pub struct HttpAsrSecondaryClient {
    client: reqwest::Client,
    base_url: String,
}

impl HttpAsrSecondaryClient {
    pub fn new(base_url: String) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url,
        }
    }
}

#[async_trait]
impl AsrSecondaryClient for HttpAsrSecondaryClient {
    async fn transcribe_segment(
        &self,
        audio_bytes: &[u8],
        language_hint: &str,
    ) -> Result<SecondaryTranscriptResult, String> {
        let url = format!("{}/transcribe", self.base_url);
        let audio_part = reqwest::multipart::Part::bytes(audio_bytes.to_vec())
            .file_name("audio.wav")
            .mime_str("audio/wav")
            .map_err(|e| e.to_string())?;
        let form = reqwest::multipart::Form::new()
            .part("audio", audio_part)
            .text("language", language_hint.to_string());
        let resp = self
            .client
            .post(&url)
            .multipart(form)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if resp.status().is_success() {
            resp.json().await.map_err(|e| e.to_string())
        } else {
            Err(format!("ASR secondary returned {}", resp.status()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn secondary_success() {
        let mock_server = MockServer::start().await;
        let body = serde_json::json!({"text": "hello", "confidence": 0.9, "language": "en"});
        Mock::given(method("POST"))
            .and(path("/transcribe"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&body))
            .mount(&mock_server)
            .await;
        let client = HttpAsrSecondaryClient::new(mock_server.uri());
        let result = client.transcribe_segment(b"audio", "en").await.unwrap();
        assert_eq!(result.text, "hello");
    }
}
