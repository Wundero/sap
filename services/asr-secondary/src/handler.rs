//! HTTP handlers and ASR engine abstraction for the secondary ASR service.
//!
//! The service exposes:
//! - `GET /health` — liveness probe.
//! - `POST /asr` — offline speech recognition on raw WAV bytes.

mod engine;
mod types;
mod wav;

pub use engine::{AsrEngine, SherpaAsrEngine};

#[cfg(test)]
pub use engine::MockAsrEngine;
pub use types::{AsrResult, TokenInfo, TranscribeResponse};
pub use wav::decode_wav;

use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::Json,
};
use std::sync::Arc;

/// Shared application state.
#[derive(Clone)]
pub struct AppState {
    /// ASR engine used to process audio.
    pub engine: Arc<dyn AsrEngine>,
}

/// Health check handler.
#[must_use]
pub async fn health() -> (StatusCode, &'static str) {
    (StatusCode::OK, "ok")
}

/// Transcribe handler: decode WAV bytes and run the ASR engine.
#[tracing::instrument(skip(state, body))]
pub async fn transcribe(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<TranscribeResponse>, (StatusCode, String)> {
    let language = headers
        .get("X-Language")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("en");

    let (samples, sample_rate) =
        decode_wav(&body).map_err(|err| (StatusCode::BAD_REQUEST, err))?;

    let result = state
        .engine
        .recognize(&samples, sample_rate, language)
        .await
        .map_err(|err| (StatusCode::INTERNAL_SERVER_ERROR, err))?;

    Ok(Json(TranscribeResponse {
        text: result.text,
        tokens: result.tokens,
        language: result.language,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request, routing::post, Router};
    use tower::ServiceExt;

    fn synthetic_wav_bytes() -> Vec<u8> {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut buffer = Vec::new();
        {
            let mut writer =
                hound::WavWriter::new(std::io::Cursor::new(&mut buffer), spec).expect("wav writer");
            for index in 0..16000 {
                let t = index as f32 / 16000.0;
                let sample = (2.0 * std::f32::consts::PI * 440.0 * t).sin();
                writer
                    .write_sample((sample * f32::from(i16::MAX)) as i16)
                    .expect("write sample");
            }
            writer.finalize().expect("finalize wav");
        }
        buffer
    }

    #[tokio::test]
    async fn transcribe_returns_json_with_mock_engine() {
        let result = AsrResult {
            text: "hello world".to_string(),
            tokens: vec![TokenInfo {
                text: "hello world".to_string(),
                confidence: 1.0,
                start: 0.0,
                end: 1.0,
            }],
            language: "en".to_string(),
        };
        let state = AppState {
            engine: Arc::new(MockAsrEngine::new(Ok(result))),
        };
        let app = Router::new()
            .route("/asr", post(transcribe))
            .with_state(state);

        let bytes = synthetic_wav_bytes();
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/asr")
                    .header("X-Language", "en")
                    .body(Body::from(bytes))
                    .expect("request"),
            )
            .await
            .expect("router response");

        assert_eq!(response.status(), StatusCode::OK);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read body");
        let json: TranscribeResponse =
            serde_json::from_slice(&body).expect("deserialize response");

        assert_eq!(json.text, "hello world");
        assert_eq!(json.language, "en");
        assert_eq!(json.tokens.len(), 1);
        assert_eq!(json.tokens[0].text, "hello world");
        assert!((json.tokens[0].confidence - 1.0).abs() < f64::EPSILON);
    }

    #[tokio::test]
    async fn transcribe_returns_400_for_invalid_wav() {
        let state = AppState {
            engine: Arc::new(MockAsrEngine::new(Ok(AsrResult {
                text: String::new(),
                tokens: Vec::new(),
                language: String::new(),
            }))),
        };
        let app = Router::new()
            .route("/asr", post(transcribe))
            .with_state(state);

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/asr")
                    .body(Body::from("not wav bytes"))
                    .expect("request"),
            )
            .await
            .expect("router response");

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
}
