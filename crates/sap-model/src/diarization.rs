use async_trait::async_trait;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DiarizationTurn {
    pub start: f64,
    pub end: f64,
    pub speaker_label: String,
}

#[async_trait]
pub trait DiarizationClient: Send + Sync {
    async fn diarize(
        &self,
        audio_bytes: &[u8],
        num_speakers: Option<u32>,
    ) -> Result<Vec<DiarizationTurn>, String>;
}

pub struct HttpDiarizationClient {
    client: reqwest::Client,
    base_url: String,
}

impl HttpDiarizationClient {
    pub fn new(base_url: String) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url,
        }
    }
}

#[async_trait]
impl DiarizationClient for HttpDiarizationClient {
    async fn diarize(
        &self,
        audio_bytes: &[u8],
        num_speakers: Option<u32>,
    ) -> Result<Vec<DiarizationTurn>, String> {
        let url = format!("{}/diarize", self.base_url);
        let audio_part = reqwest::multipart::Part::bytes(audio_bytes.to_vec())
            .file_name("audio.wav")
            .mime_str("audio/wav")
            .map_err(|e| e.to_string())?;
        let mut form = reqwest::multipart::Form::new().part("audio", audio_part);
        if let Some(n) = num_speakers {
            form = form.text("num_speakers", n.to_string());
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
            Err(format!("Diarization returned {}", resp.status()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn diarize_two_speakers() {
        let mock_server = MockServer::start().await;
        let body = serde_json::json!([
            {"start": 0.0, "end": 1.0, "speaker_label": "A"},
            {"start": 1.0, "end": 2.0, "speaker_label": "B"}
        ]);
        Mock::given(method("POST"))
            .and(path("/diarize"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&body))
            .mount(&mock_server)
            .await;
        let client = HttpDiarizationClient::new(mock_server.uri());
        let turns = client.diarize(b"audio", Some(2)).await.unwrap();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].speaker_label, "A");
        assert_eq!(turns[1].speaker_label, "B");
    }

    #[tokio::test]
    async fn diarize_auto_detect() {
        let mock_server = MockServer::start().await;
        let body = serde_json::json!([
            {"start": 0.0, "end": 3.0, "speaker_label": "SPK0"}
        ]);
        Mock::given(method("POST"))
            .and(path("/diarize"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&body))
            .mount(&mock_server)
            .await;
        let client = HttpDiarizationClient::new(mock_server.uri());
        let turns = client.diarize(b"audio", None).await.unwrap();
        assert_eq!(turns.len(), 1);
    }
}
