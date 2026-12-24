//! Integration smoke test for the diarization HTTP service.
//!
//! This test is ignored by default because it requires model files to run
//! against the real Sherpa-onnx diarizer. When run with `--ignored`, it
//! currently exercises the endpoint shape using an in-memory mock.

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
    routing::{get, post},
};
use onnx_diarization::handler::{AppState, MockDiarizer, SpeakerEmbedder, diarize, health};
use std::io::Cursor;
use std::sync::Arc;
use tower::util::ServiceExt;

fn make_test_wav() -> Vec<u8> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut buf = Vec::new();
    {
        let mut writer = hound::WavWriter::new(Cursor::new(&mut buf), spec).unwrap();
        for i in 0..16_000 {
            let sample = (((i as f32) / 16_000.0 * 2.0 * std::f32::consts::PI * 440.0).sin()
                * f32::from(i16::MAX)) as i16;
            writer.write_sample(sample).unwrap();
        }
        writer.finalize().unwrap();
    }
    buf
}

struct MockEmbedder;

#[async_trait::async_trait]
impl SpeakerEmbedder for MockEmbedder {
    async fn embed(&self, _samples: &[f32], _sample_rate: u32) -> Result<Vec<f32>, String> {
        Ok(vec![0.5])
    }
}

fn test_app() -> Router {
    let state = AppState {
        diarizer: Arc::new(MockDiarizer),
        embedder: Arc::new(MockEmbedder),
    };
    Router::new()
        .route("/health", get(health))
        .route("/diarize", post(diarize))
        .with_state(state)
}

#[tokio::test]
#[ignore = "requires model files; run with --ignored after fetching models"]
async fn health_returns_ok() {
    let app = test_app();
    let response = app
        .oneshot(
            Request::builder()
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
#[ignore = "requires model files; run with --ignored after fetching models"]
async fn diarize_returns_turns() {
    let app = test_app();
    let wav = make_test_wav();
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/diarize")
                .header("X-Min-Speakers", "2")
                .header("X-Max-Speakers", "2")
                .body(Body::from(wav))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let turns = json.get("turns").and_then(|t| t.as_array()).unwrap();
    assert!(!turns.is_empty());
    for turn in turns {
        assert!(turn.get("start").and_then(|v| v.as_f64()).is_some());
        assert!(turn.get("end").and_then(|v| v.as_f64()).is_some());
        assert!(turn.get("speaker").and_then(|v| v.as_str()).is_some());
    }
}
