use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// One speaker turn within a diarization result.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DiarizationTurn {
    /// Start time in seconds.
    pub start: f64,
    /// End time in seconds.
    pub end: f64,
    /// Speaker identifier, e.g. `speaker_00`.
    pub speaker: String,
}

/// Client contract for the speaker diarization service.
#[async_trait]
pub trait DiarizationClient: Send + Sync {
    /// Diarize raw WAV audio, optionally constraining the speaker count to
    /// `[min_speakers, max_speakers]`. A `None` bound is unconstrained
    /// (`None` min = 0, `None` max = auto-detect).
    ///
    /// # Errors
    ///
    /// Returns a string error on transport failure, non-2xx status, or an
    /// unparseable response.
    async fn diarize(
        &self,
        audio_bytes: &[u8],
        min_speakers: Option<u32>,
        max_speakers: Option<u32>,
    ) -> Result<Vec<DiarizationTurn>, String>;
}

/// HTTP client for the diarization service (`POST /diarize`).
pub struct HttpDiarizationClient {
    client: reqwest::Client,
    base_url: String,
}

impl HttpDiarizationClient {
    /// Build a client against `base_url`.
    #[must_use]
    pub fn new(base_url: String) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url,
        }
    }
}

/// Response body returned by the diarization service.
#[derive(Debug, Deserialize)]
struct DiarizeResponse {
    turns: Vec<DiarizationTurn>,
}

#[async_trait]
impl DiarizationClient for HttpDiarizationClient {
    async fn diarize(
        &self,
        audio_bytes: &[u8],
        min_speakers: Option<u32>,
        max_speakers: Option<u32>,
    ) -> Result<Vec<DiarizationTurn>, String> {
        let url = format!("{}/diarize", self.base_url);
        let mut request = self.client.post(&url).body(audio_bytes.to_vec());
        if let Some(min) = min_speakers {
            request = request.header("X-Min-Speakers", min.to_string());
        }
        if let Some(max) = max_speakers {
            request = request.header("X-Max-Speakers", max.to_string());
        }

        let resp = request.send().await.map_err(|e| e.to_string())?;

        if !resp.status().is_success() {
            return Err(format!("diarization returned {}", resp.status()));
        }

        let parsed: DiarizeResponse = resp.json().await.map_err(|e| e.to_string())?;
        Ok(parsed.turns)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn turns_body() -> serde_json::Value {
        serde_json::json!({
            "turns": [
                { "start": 0.0, "end": 1.0, "speaker": "speaker_00" },
                { "start": 1.0, "end": 2.0, "speaker": "speaker_01" }
            ]
        })
    }

    #[tokio::test]
    async fn diarize_two_speakers() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/diarize"))
            .respond_with(ResponseTemplate::new(200).set_body_json(turns_body()))
            .mount(&server)
            .await;

        let client = HttpDiarizationClient::new(server.uri());
        let turns = client.diarize(b"audio", Some(2), Some(2)).await.unwrap();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].speaker, "speaker_00");
        assert_eq!(turns[1].speaker, "speaker_01");
    }

    #[tokio::test]
    async fn diarize_auto_detect_sends_no_speaker_headers() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/diarize"))
            .and(|request: &wiremock::Request| {
                !request.headers.contains_key("x-min-speakers")
                    && !request.headers.contains_key("x-max-speakers")
            })
            .respond_with(ResponseTemplate::new(200).set_body_json(turns_body()))
            .mount(&server)
            .await;

        let client = HttpDiarizationClient::new(server.uri());
        let turns = client.diarize(b"audio", None, None).await.unwrap();
        assert_eq!(turns.len(), 2);
    }

    #[tokio::test]
    async fn diarize_sends_min_speaker_header_only() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/diarize"))
            .and(header("X-Min-Speakers", "2"))
            .and(|request: &wiremock::Request| !request.headers.contains_key("x-max-speakers"))
            .respond_with(ResponseTemplate::new(200).set_body_json(turns_body()))
            .mount(&server)
            .await;

        let client = HttpDiarizationClient::new(server.uri());
        let turns = client.diarize(b"audio", Some(2), None).await.unwrap();
        assert_eq!(turns.len(), 2);
    }

    #[tokio::test]
    async fn diarize_sends_max_speaker_header_only() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/diarize"))
            .and(header("X-Max-Speakers", "4"))
            .and(|request: &wiremock::Request| !request.headers.contains_key("x-min-speakers"))
            .respond_with(ResponseTemplate::new(200).set_body_json(turns_body()))
            .mount(&server)
            .await;

        let client = HttpDiarizationClient::new(server.uri());
        let turns = client.diarize(b"audio", None, Some(4)).await.unwrap();
        assert_eq!(turns.len(), 2);
    }

    #[tokio::test]
    async fn diarize_sends_both_speaker_headers() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/diarize"))
            .and(header("X-Min-Speakers", "2"))
            .and(header("X-Max-Speakers", "4"))
            .respond_with(ResponseTemplate::new(200).set_body_json(turns_body()))
            .mount(&server)
            .await;

        let client = HttpDiarizationClient::new(server.uri());
        let turns = client.diarize(b"audio", Some(2), Some(4)).await.unwrap();
        assert_eq!(turns.len(), 2);
    }
}
