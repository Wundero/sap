use async_trait::async_trait;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Token {
    pub text: String,
    pub confidence: f64,
    pub start: f64,
    pub end: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PrimaryTranscriptResult {
    pub text: String,
    pub tokens: Vec<Token>,
    pub language: String,
    pub confidence: f64,
}

#[async_trait]
pub trait AsrPrimaryClient: Send + Sync {
    async fn transcribe(
        &self,
        audio_bytes: &[u8],
        keyterms: Option<&[String]>,
    ) -> Result<PrimaryTranscriptResult, String>;
}

pub struct HttpAsrPrimaryClient {
    client: reqwest::Client,
    base_url: String,
}

impl HttpAsrPrimaryClient {
    pub fn new(base_url: String) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url,
        }
    }
}

#[async_trait]
impl AsrPrimaryClient for HttpAsrPrimaryClient {
    async fn transcribe(
        &self,
        audio_bytes: &[u8],
        keyterms: Option<&[String]>,
    ) -> Result<PrimaryTranscriptResult, String> {
        let url = format!("{}/transcribe", self.base_url);
        let audio_part = reqwest::multipart::Part::bytes(audio_bytes.to_vec())
            .file_name("audio.wav")
            .mime_str("audio/wav")
            .map_err(|e| e.to_string())?;
        let mut form = reqwest::multipart::Form::new().part("audio", audio_part);
        if let Some(terms) = keyterms {
            form = form.text("keyterms", terms.join(","));
        }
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
            Err(format!("ASR primary returned {}", resp.status()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn primary_success() {
        let mock_server = MockServer::start().await;
        let body = serde_json::json!({
            "text": "hello world",
            "tokens": [],
            "language": "en",
            "confidence": 0.95
        });
        Mock::given(method("POST"))
            .and(path("/transcribe"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&body))
            .mount(&mock_server)
            .await;
        let client = HttpAsrPrimaryClient::new(mock_server.uri());
        let result = client.transcribe(b"fake audio", None).await.unwrap();
        assert_eq!(result.text, "hello world");
        assert_eq!(result.language, "en");
        assert!((result.confidence - 0.95).abs() < 0.001);
    }

    #[tokio::test]
    async fn primary_server_error() {
        let mock_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/transcribe"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&mock_server)
            .await;
        let client = HttpAsrPrimaryClient::new(mock_server.uri());
        let result = client.transcribe(b"fake audio", None).await;
        assert!(result.is_err());
    }
}
