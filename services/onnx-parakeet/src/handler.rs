//! HTTP handlers and ASR engine abstraction for the tertiary ASR service.
//!
//! The service exposes:
//! - `GET /health` — liveness probe.
//! - `POST /asr` — offline speech recognition on raw WAV bytes.

use async_trait::async_trait;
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
use serde::{Deserialize, Serialize};
use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig, OfflineRecognizerResult};
use std::{io::Cursor, sync::Arc};
use tokio::sync::{mpsc, oneshot};

/// A single recognized token with time boundaries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenInfo {
    /// Token text.
    pub text: String,
    /// Confidence score derived from token log-probability (1.0 when unavailable).
    pub confidence: f64,
    /// Start time in seconds.
    pub start: f64,
    /// End time in seconds.
    pub end: f64,
}

/// Result of running the ASR engine on an audio segment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AsrResult {
    /// Full transcript text.
    pub text: String,
    /// Per-token details.
    pub tokens: Vec<TokenInfo>,
    /// Detected or requested language code.
    pub language: String,
}

/// Response body returned by `POST /asr`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscribeResponse {
    /// Full transcript text.
    pub text: String,
    /// Per-token details.
    pub tokens: Vec<TokenInfo>,
    /// Detected or requested language code.
    pub language: String,
    /// Versioned model usage report.
    #[serde(default)]
    pub usage: ModelUsageReport,
}

/// Error response body carrying the usage contract report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorResponse {
    /// Human-readable error message.
    pub error: String,
    /// Versioned model usage report for the failed request.
    pub usage: ModelUsageReport,
}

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

/// Abstraction over an offline ASR engine.
#[async_trait]
#[allow(clippy::double_must_use)]
pub trait AsrEngine: Send + Sync {
    /// Recognize speech in `samples` at `sample_rate` Hz, using `language` as a hint.
    async fn recognize(
        &self,
        samples: &[f32],
        sample_rate: i32,
        language: &str,
    ) -> Result<AsrResult, String>;
}

/// Internal request sent to the recognizer worker thread.
struct RecognitionRequest {
    samples: Vec<f32>,
    sample_rate: i32,
    language: String,
    response_tx: oneshot::Sender<Result<AsrResult, String>>,
}

/// ASR engine backed by sherpa-onnx.
///
/// The `OfflineRecognizer` type is not `Send`/`Sync` because it wraps a raw C
/// pointer. To share the engine across Axum's multi-threaded runtime while
/// keeping the recognizer on a single thread, this struct owns only an async
/// channel to a dedicated worker thread that actually holds the recognizer.
#[derive(Clone)]
pub struct SherpaAsrEngine {
    sender: mpsc::Sender<RecognitionRequest>,
}

impl SherpaAsrEngine {
    /// Create a new engine from a sherpa-onnx recognizer config.
    ///
    /// # Errors
    ///
    /// Returns an error if the recognizer cannot be initialized.
    pub fn create(config: OfflineRecognizerConfig) -> Result<Self, String> {
        let (sender, mut receiver) = mpsc::channel::<RecognitionRequest>(32);
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();

        std::thread::spawn(move || {
            let Some(recognizer) = OfflineRecognizer::create(&config) else {
                let _ = ready_tx.send(Err(
                    "failed to create sherpa-onnx offline recognizer".to_string()
                ));
                return;
            };

            let _ = ready_tx.send(Ok(()));

            while let Some(request) = receiver.blocking_recv() {
                let result = Self::run_recognition(&recognizer, &request);
                let _ = request.response_tx.send(result);
            }
        });

        ready_rx
            .recv()
            .map_err(|_| "recognizer worker thread panicked during startup".to_string())??;

        Ok(Self { sender })
    }

    fn run_recognition(
        recognizer: &OfflineRecognizer,
        request: &RecognitionRequest,
    ) -> Result<AsrResult, String> {
        let stream = recognizer.create_stream();
        stream.accept_waveform(request.sample_rate, &request.samples);
        recognizer.decode(&stream);
        let result = stream
            .get_result()
            .ok_or_else(|| "failed to get recognition result".to_string())?;
        Ok(map_result(result, &request.language))
    }
}

#[async_trait]
impl AsrEngine for SherpaAsrEngine {
    async fn recognize(
        &self,
        samples: &[f32],
        sample_rate: i32,
        language: &str,
    ) -> Result<AsrResult, String> {
        let (response_tx, response_rx) = oneshot::channel();
        let request = RecognitionRequest {
            samples: samples.to_vec(),
            sample_rate,
            language: language.to_string(),
            response_tx,
        };

        self.sender
            .send(request)
            .await
            .map_err(|_| "recognizer worker is no longer running".to_string())?;

        response_rx
            .await
            .map_err(|_| "recognizer result channel closed".to_string())?
    }
}

fn token_confidence(log_probs: &[f32], index: usize) -> f64 {
    log_probs
        .get(index)
        .map_or(1.0, |value| f64::from(value.clamp(-20.0, 0.0).exp()))
}

/// Map a sherpa-onnx result into the service-level `AsrResult`.
fn map_result(result: OfflineRecognizerResult, language: &str) -> AsrResult {
    let tokens = match (&result.tokens, &result.timestamps, &result.durations) {
        (tokens, Some(timestamps), Some(durations)) => tokens
            .iter()
            .enumerate()
            .map(|(index, text)| {
                let start = f64::from(*timestamps.get(index).unwrap_or(&0.0));
                let duration = f64::from(*durations.get(index).unwrap_or(&0.0));
                TokenInfo {
                    text: text.clone(),
                    confidence: token_confidence(&result.ys_log_probs, index),
                    start,
                    end: start + duration,
                }
            })
            .collect(),
        (tokens, _, _) => tokens
            .iter()
            .enumerate()
            .map(|(index, text)| TokenInfo {
                text: text.clone(),
                confidence: token_confidence(&result.ys_log_probs, index),
                start: 0.0,
                end: 0.0,
            })
            .collect(),
    };

    AsrResult {
        text: result.text,
        tokens,
        language: language.to_string(),
    }
}

/// Decode a WAV file from raw bytes into normalized f32 samples and sample rate.
///
/// # Errors
///
/// Returns an error if the bytes are not a valid WAV file or contain an
/// unsupported sample format.
pub fn decode_wav(bytes: &[u8]) -> Result<(Vec<f32>, i32), String> {
    let cursor = Cursor::new(bytes.to_vec());
    let mut reader = hound::WavReader::new(cursor).map_err(|err| format!("invalid wav: {err}"))?;
    let spec = reader.spec();
    let sample_rate = i32::try_from(spec.sample_rate)
        .map_err(|_| format!("unsupported sample rate: {}", spec.sample_rate))?;

    let max = f32::from(i16::MAX);
    let samples: Result<Vec<f32>, _> = reader
        .samples::<i16>()
        .map(|sample| sample.map(|value| f32::from(value) / max))
        .collect();

    let samples = samples.map_err(|err| format!("wav sample decode error: {err}"))?;
    Ok((samples, sample_rate))
}

/// Health check handler.
#[must_use]
pub async fn health() -> (StatusCode, &'static str) {
    (StatusCode::OK, "ok")
}

const MODEL: &str = "parakeet-tdt";

fn tracker() -> std::sync::Arc<sap_telemetry::UsageTracker> {
    sap_telemetry::usage::service_tracker(
        "transcribe:parakeet-tdt",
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

    let started = std::time::Instant::now();
    let audio_seconds = (sample_rate > 0).then(|| samples.len() as f64 / f64::from(sample_rate));
    let tracker = tracker();
    let ticket = tracker.begin(audio_seconds.unwrap_or(1.0), 0.0);
    let result = state
        .engine
        .recognize(&samples, sample_rate, language)
        .await;
    let elapsed = started.elapsed();
    let result = match result {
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
    let (result, usage) = result;

    Ok(Json(TranscribeResponse {
        text: result.text,
        tokens: result.tokens,
        language: result.language,
        usage,
    }))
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

/// Mock ASR engine for unit tests.
#[cfg(test)]
pub struct MockAsrEngine {
    result: Result<AsrResult, String>,
}

#[cfg(test)]
impl MockAsrEngine {
    /// Create a mock that always returns `result`.
    #[must_use]
    pub fn new(result: Result<AsrResult, String>) -> Self {
        Self { result }
    }
}

#[cfg(test)]
#[async_trait]
impl AsrEngine for MockAsrEngine {
    async fn recognize(
        &self,
        _samples: &[f32],
        _sample_rate: i32,
        language: &str,
    ) -> Result<AsrResult, String> {
        match &self.result {
            Ok(result) => Ok(AsrResult {
                text: result.text.clone(),
                tokens: result.tokens.clone(),
                language: language.to_string(),
            }),
            Err(err) => Err(err.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Body, http::Request, routing::post};
    use std::io::Cursor;
    use tower::util::ServiceExt;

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
                hound::WavWriter::new(Cursor::new(&mut buffer), spec).expect("wav writer");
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

    #[test]
    fn decode_wav_parses_synthetic_mono_i16() {
        let bytes = synthetic_wav_bytes();
        let (samples, rate) = decode_wav(&bytes).expect("decode wav");
        assert_eq!(rate, 16000);
        assert_eq!(samples.len(), 16000);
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
