//! HTTP handlers and ASR engine abstraction for the secondary ASR service.
//!
//! The service exposes:
//! - `GET /health` — liveness probe.
//! - `POST /asr` — offline speech recognition on raw WAV bytes.

#![allow(clippy::items_after_test_module)]

mod engine;
mod types;
mod wav;

pub use engine::{AsrEngine, SherpaAsrEngine};

#[cfg(test)]
pub use engine::MockAsrEngine;
pub use types::{AsrResult, ErrorResponse, TokenInfo, TranscribeResponse};
pub use wav::decode_wav;

use axum::{
    body::Bytes,
    extract::{Request, State},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{AUTHORIZATION, WWW_AUTHENTICATE},
    },
    middleware::Next,
    response::{IntoResponse, Json, Response},
};
use sap_telemetry::measurement::MeasurementOutcome;
use sap_telemetry::usage::{BatchBasis, ModelUsageReport};
use serde::Deserialize;
use std::sync::Arc;

/// Shared application state.
#[derive(Clone)]
pub struct AppState {
    /// ASR engine used to process audio.
    pub engine: Arc<dyn AsrEngine>,
}

/// Rejects requests without the configured internal bearer token.
pub async fn require_bearer(
    State(expected): State<Option<String>>,
    request: Request,
    next: Next,
) -> Response {
    let Some(expected) = expected.as_deref() else {
        return next.run(request).await;
    };
    let authorized = request
        .headers()
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|token| constant_time_eq(token.as_bytes(), expected.as_bytes()));
    if authorized {
        next.run(request).await
    } else {
        let mut response = StatusCode::UNAUTHORIZED.into_response();
        response
            .headers_mut()
            .insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        response
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0_u8;
    for (a, b) in left.iter().zip(right) {
        difference |= a ^ b;
    }
    difference == 0
}

/// Health check handler.
#[must_use]
pub async fn health() -> (StatusCode, &'static str) {
    (StatusCode::OK, "ok")
}

const MODEL: &str = "whisper-large-v3";

fn tracker() -> std::sync::Arc<sap_telemetry::UsageTracker> {
    sap_telemetry::usage::service_tracker(
        "transcribe:whisper-large-v3",
        sap_telemetry::usage::env_uses_gpu(false),
        BatchBasis::AudioSeconds,
    )
}

fn error_response(
    status: StatusCode,
    error: impl Into<String>,
) -> (StatusCode, Json<ErrorResponse>) {
    let report = ModelUsageReport::estimate(
        "transcribe",
        MODEL,
        None,
        0.0,
        0.0,
        MeasurementOutcome::Failed,
        Some("invalid_request"),
    );
    (
        status,
        Json(ErrorResponse {
            error: error.into(),
            usage: report,
        }),
    )
}

/// Transcribe handler: decode WAV bytes and run the ASR engine.
#[tracing::instrument(skip(state, body))]
#[allow(clippy::result_large_err)]
pub async fn transcribe(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<TranscribeResponse>, (StatusCode, Json<ErrorResponse>)> {
    let language = headers
        .get("X-Language")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.trim().is_empty() && !value.trim().eq_ignore_ascii_case("auto"))
        .unwrap_or("");

    let (samples, sample_rate) =
        decode_wav(&body).map_err(|err| error_response(StatusCode::BAD_REQUEST, err))?;
    let trimmed = sap_audio::io::trim_near_silent_edges_with_offset(
        &samples,
        u32::try_from(sample_rate).unwrap_or(16_000),
        sap_audio::io::EDGE_KEEP_MS,
    );
    let audio_seconds =
        (sample_rate > 0).then(|| trimmed.samples.len() as f64 / f64::from(sample_rate));
    if trimmed.is_empty() {
        let tracker = tracker();
        let ticket = tracker.begin(1.0, 0.0);
        let report = tracker.finish(
            ticket,
            "transcribe",
            MODEL,
            None,
            Some(0.0),
            None,
            MeasurementOutcome::Succeeded,
            None,
        );
        return Ok(Json(TranscribeResponse {
            text: String::new(),
            tokens: Vec::new(),
            language: language.to_owned(),
            usage: report,
        }));
    }
    let offset_seconds = trimmed.start_seconds();
    let original_seconds = trimmed.original_duration_seconds();

    let started = std::time::Instant::now();
    let tracker = tracker();
    let ticket = tracker.begin(audio_seconds.unwrap_or(1.0), 0.0);
    let result = state
        .engine
        .recognize(&trimmed.samples, sample_rate, language)
        .await;
    let elapsed = started.elapsed();
    let mut result = match result {
        Ok(result) => {
            let report = tracker.finish(
                ticket,
                "transcribe",
                MODEL,
                None,
                audio_seconds,
                None,
                MeasurementOutcome::Succeeded,
                None,
            );
            sap_telemetry::model_call::record_server_operation_report(
                "transcribe",
                MODEL,
                elapsed,
                audio_seconds,
                None,
                report.clone(),
            );
            (result, report)
        }
        Err(err) => {
            let report = tracker.finish(
                ticket,
                "transcribe",
                MODEL,
                None,
                audio_seconds,
                None,
                MeasurementOutcome::Failed,
                Some("model_error"),
            );
            sap_telemetry::model_call::record_server_operation_report(
                "transcribe",
                MODEL,
                elapsed,
                audio_seconds,
                Some("model_error"),
                report.clone(),
            );
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: err,
                    usage: report,
                }),
            ));
        }
    };
    let usage = result.1;
    let result = &mut result.0;
    for token in &mut result.tokens {
        let start = (token.start + offset_seconds).clamp(0.0, original_seconds);
        let end = (token.end + offset_seconds).clamp(start, original_seconds.max(start));
        token.start = start;
        token.end = end;
    }

    Ok(Json(TranscribeResponse {
        text: result.text.clone(),
        tokens: result.tokens.clone(),
        language: result.language.clone(),
        usage,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Body, http::Request, routing::post};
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

    fn wav_with_leading_silence(silence_secs: f32, speech_secs: f32) -> Vec<u8> {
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
            for _ in 0..(16000.0 * silence_secs) as usize {
                writer.write_sample(0_i16).expect("write silence");
            }
            for index in 0..(16000.0 * speech_secs) as usize {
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
        let json: TranscribeResponse = serde_json::from_slice(&body).expect("deserialize response");

        assert_eq!(json.text, "hello world");
        assert_eq!(json.language, "en");
        assert_eq!(json.usage.contract_version, 1);
        assert_eq!(json.usage.operation, "transcribe");
        assert_eq!(json.tokens.len(), 1);
        assert_eq!(json.tokens[0].text, "hello world");
        assert!((json.tokens[0].confidence - 1.0).abs() < f64::EPSILON);
    }

    #[tokio::test]
    async fn transcribe_offsets_tokens_after_trimmed_leading_silence() {
        let state = AppState {
            engine: Arc::new(MockAsrEngine::new(Ok(AsrResult {
                text: "hello".to_string(),
                tokens: vec![TokenInfo {
                    text: "hello".to_string(),
                    confidence: 1.0,
                    start: 0.0,
                    end: 0.5,
                }],
                language: "en".to_string(),
            }))),
        };
        let app = Router::new()
            .route("/asr", post(transcribe))
            .with_state(state);
        let bytes = wav_with_leading_silence(2.0, 0.5);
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
        let json: TranscribeResponse = serde_json::from_slice(&body).expect("deserialize response");
        assert_eq!(json.tokens.len(), 1);
        assert!(json.tokens[0].start > 1.4, "{}", json.tokens[0].start);
        assert!((json.tokens[0].end - json.tokens[0].start - 0.5).abs() < 0.01);
    }

    #[tokio::test]
    async fn all_silent_audio_returns_empty_without_calling_engine() {
        let state = AppState {
            engine: Arc::new(MockAsrEngine::new(Ok(AsrResult {
                text: "invented".to_string(),
                tokens: Vec::new(),
                language: "en".to_string(),
            }))),
        };
        let app = Router::new()
            .route("/asr", post(transcribe))
            .with_state(state);
        let bytes = wav_with_leading_silence(1.0, 0.0);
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
        let json: TranscribeResponse = serde_json::from_slice(&body).expect("deserialize response");
        assert!(json.text.is_empty());
        assert!(json.tokens.is_empty());
    }

    #[tokio::test]
    async fn transcribe_treats_missing_or_auto_language_as_unknown() {
        let state = AppState {
            engine: Arc::new(MockAsrEngine::new(Ok(AsrResult {
                text: "hello".to_string(),
                tokens: Vec::new(),
                language: "en".to_string(),
            }))),
        };
        let app = Router::new()
            .route("/asr", post(transcribe))
            .with_state(state);
        let bytes = synthetic_wav_bytes();
        for header in [None, Some("auto")] {
            let mut request = Request::builder().method("POST").uri("/asr");
            if let Some(header) = header {
                request = request.header("X-Language", header);
            }
            let response = app
                .clone()
                .oneshot(request.body(Body::from(bytes.clone())).expect("request"))
                .await
                .expect("router response");
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("read body");
            let json: TranscribeResponse =
                serde_json::from_slice(&body).expect("deserialize response");
            assert_eq!(json.language, "");
        }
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

    #[tokio::test]
    async fn require_bearer_enforces_configured_token() {
        use axum::middleware;

        let mock_state = || AppState {
            engine: Arc::new(MockAsrEngine::new(Ok(AsrResult {
                text: "ok".to_string(),
                tokens: Vec::new(),
                language: "en".to_string(),
            }))),
        };
        let protected = Router::new()
            .route("/asr", post(transcribe))
            .route_layer(middleware::from_fn_with_state(
                Some("secret".to_string()),
                require_bearer,
            ))
            .with_state(mock_state());
        let open = Router::new()
            .route("/asr", post(transcribe))
            .route_layer(middleware::from_fn_with_state(None, require_bearer))
            .with_state(mock_state());
        let wav = synthetic_wav_bytes();

        let missing = protected
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/asr")
                    .body(Body::from(wav.clone()))
                    .expect("request"),
            )
            .await
            .expect("router response");
        assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);

        let wrong = protected
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/asr")
                    .header("Authorization", "Bearer wrong")
                    .body(Body::from(wav.clone()))
                    .expect("request"),
            )
            .await
            .expect("router response");
        assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);

        let accepted = protected
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/asr")
                    .header("Authorization", "Bearer secret")
                    .body(Body::from(wav.clone()))
                    .expect("request"),
            )
            .await
            .expect("router response");
        assert_eq!(accepted.status(), StatusCode::OK);

        let unconfigured = open
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/asr")
                    .body(Body::from(wav))
                    .expect("request"),
            )
            .await
            .expect("router response");
        assert_eq!(unconfigured.status(), StatusCode::OK);
    }
}

/// Request to fetch a bounded audio range from a storage HTTP URL.
#[derive(Debug, Deserialize)]
pub struct SourceRequest {
    /// HTTP URL of the audio object.
    pub url: String,
    /// Optional inclusive starting byte.
    pub start_byte: Option<u64>,
    /// Optional inclusive ending byte.
    pub end_byte: Option<u64>,
    /// Language hint forwarded to recognition.
    #[serde(default)]
    pub language: Option<String>,
}

/// Storage-source transcription: the service fetches only the requested byte range.
#[allow(clippy::result_large_err)]
pub async fn transcribe_source(
    state: State<AppState>,
    Json(request): Json<SourceRequest>,
) -> Result<Json<TranscribeResponse>, (StatusCode, Json<ErrorResponse>)> {
    let mut get = reqwest::Client::new().get(&request.url);
    if let (Some(start), Some(end)) = (request.start_byte, request.end_byte) {
        get = get.header("Range", format!("bytes={start}-{end}"));
    } else if let Some(start) = request.start_byte {
        get = get.header("Range", format!("bytes={start}-"));
    }
    let response = get
        .send()
        .await
        .map_err(|error| error_response(StatusCode::BAD_GATEWAY, error.to_string()))?;
    if !response.status().is_success() {
        return Err(error_response(
            StatusCode::BAD_GATEWAY,
            format!("storage source returned {}", response.status()),
        ));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| error_response(StatusCode::BAD_GATEWAY, error.to_string()))?;
    let mut headers = HeaderMap::new();
    if let Some(language) = request.language {
        let value = language
            .parse()
            .map_err(|_| error_response(StatusCode::BAD_REQUEST, "invalid language"))?;
        headers.insert("X-Language", value);
    }
    transcribe(state, headers, bytes).await
}
