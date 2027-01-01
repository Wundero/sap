//! HTTP handlers and diarization logic for the diarization service.

use async_trait::async_trait;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Request, State},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{AUTHORIZATION, WWW_AUTHENTICATE},
    },
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use sap_processing::decode_pcm16k;
use sap_telemetry::measurement::MeasurementOutcome;
use sap_telemetry::usage::{BatchBasis, ModelUsageReport};
use serde::Serialize;
use sherpa_onnx::{OfflineSpeakerDiarization, OfflineSpeakerDiarizationConfig};
use std::io::Cursor;
use std::sync::Arc;

use crate::clustering::{cluster_constrained, unique_speaker_count};
use sap_processing::diarization::DiarizationBackend;
use sap_processing::{AudioInput, DiarizationTurn as BackendTurn, TranscribePolicy};

/// Maximum accepted audio request body size, large enough for a 3-hour
/// 16 kHz mono PCM16 WAV recording (~346 MB).
pub const MAX_AUDIO_BODY_BYTES: usize = 512 * 1024 * 1024;

/// Builds the diarization service router with an explicit audio body limit.
pub fn router(state: AppState, internal_token: Option<String>) -> Router {
    let protected = Router::new()
        .route("/diarize", post(diarize))
        .route("/embed", post(embed))
        .route_layer(middleware::from_fn_with_state(
            internal_token,
            require_bearer,
        ))
        .with_state(state);

    Router::new()
        .route("/health", get(health))
        .merge(protected)
        .layer(DefaultBodyLimit::max(MAX_AUDIO_BODY_BYTES))
}

/// One speaker turn within a diarization result.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DiarizationTurn {
    /// Start time in seconds.
    pub start: f64,
    /// End time in seconds.
    pub end: f64,
    /// Speaker identifier, e.g. `speaker_00`.
    pub speaker: String,
}

/// Response body returned by `POST /diarize`.
#[derive(Debug, Clone, Serialize)]
pub struct DiarizeResponse {
    /// Speaker turns sorted by start time.
    pub turns: Vec<DiarizationTurn>,
    /// Versioned model usage report.
    pub usage: ModelUsageReport,
}

/// Error response body carrying the usage contract report.
#[derive(Debug, Clone, Serialize)]
pub struct ErrorResponse {
    /// Human-readable error message.
    pub error: String,
    /// Versioned model usage report for the failed request.
    pub usage: ModelUsageReport,
}

/// Shared application state.
#[derive(Clone)]
pub struct AppState {
    /// The diarizer implementation used by request handlers.
    pub diarizer: Arc<dyn Diarizer>,
    /// Speaker embedding extractor used for snippet enrollment.
    pub embedder: Arc<dyn SpeakerEmbedder>,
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

/// Extracts a fixed-dimension speaker embedding from mono `f32` samples.
#[async_trait]
#[allow(clippy::double_must_use)]
pub trait SpeakerEmbedder: Send + Sync {
    /// Returns the embedding for the supplied samples.
    async fn embed(&self, samples: &[f32], sample_rate: u32) -> Result<Vec<f32>, String>;
}

/// sherpa-onnx 3D-Speaker embedding extractor.
pub struct SherpaEmbedder {
    model_path: String,
    num_threads: i32,
}

impl SherpaEmbedder {
    /// Creates an extractor using the model at `model_path`.
    #[must_use]
    pub fn new(model_path: String, num_threads: i32) -> Self {
        Self {
            model_path,
            num_threads,
        }
    }
}

#[async_trait]
impl SpeakerEmbedder for SherpaEmbedder {
    async fn embed(&self, samples: &[f32], sample_rate: u32) -> Result<Vec<f32>, String> {
        let model_path = self.model_path.clone();
        let num_threads = self.num_threads;
        let samples = samples.to_vec();
        tokio::task::spawn_blocking(move || {
            extract_embedding(&model_path, &samples, sample_rate, num_threads)
        })
        .await
        .map_err(|error| format!("embedding task failed: {error}"))?
    }
}

fn extract_embedding(
    model_path: &str,
    samples: &[f32],
    sample_rate: u32,
    num_threads: i32,
) -> Result<Vec<f32>, String> {
    let config = sherpa_onnx::SpeakerEmbeddingExtractorConfig {
        model: Some(model_path.to_owned()),
        num_threads,
        ..Default::default()
    };
    let extractor = sherpa_onnx::SpeakerEmbeddingExtractor::create(&config)
        .ok_or_else(|| "failed to create speaker embedding extractor".to_owned())?;
    let stream = extractor
        .create_stream()
        .ok_or_else(|| "failed to create embedding stream".to_owned())?;
    stream.accept_waveform(sample_rate as i32, samples);
    stream.input_finished();
    if !extractor.is_ready(&stream) {
        return Err("embedding stream not ready".to_owned());
    }
    extractor
        .compute(&stream)
        .ok_or_else(|| "embedding computation failed".to_owned())
}

/// Abstraction over speaker diarization engines.
#[async_trait]
#[allow(clippy::double_must_use)]
pub trait Diarizer: Send + Sync {
    /// Run diarization on mono f32 samples, constraining the speaker count
    /// to `[min_speakers, max_speakers]` where present.
    ///
    /// # Errors
    ///
    /// Returns an error string if diarization fails.
    async fn diarize(
        &self,
        samples: Vec<f32>,
        sample_rate: u32,
        min_speakers: Option<u32>,
        max_speakers: Option<u32>,
    ) -> Result<Vec<DiarizationTurn>, String>;
}

/// Sherpa-onnx based diarizer.
///
/// The underlying `OfflineSpeakerDiarization` is recreated on every call because
/// it is not safe to reuse across concurrent requests.
pub struct SherpaDiarizer {
    /// Base configuration. The clustering `num_clusters` field is adjusted per request.
    config: OfflineSpeakerDiarizationConfig,
}

impl SherpaDiarizer {
    /// Build a diarizer from a base configuration.
    #[must_use]
    pub fn new(config: OfflineSpeakerDiarizationConfig) -> Self {
        Self { config }
    }

    /// Run a single clustering pass with `num_clusters` (`-1` = auto).
    /// Returns the speaker turns and the number of distinct speakers.
    fn run(
        &self,
        samples: &[f32],
        num_clusters: i32,
    ) -> Result<(Vec<DiarizationTurn>, usize), String> {
        let mut config = self.config.clone();
        config.clustering.num_clusters = num_clusters;

        let diarizer = OfflineSpeakerDiarization::create(&config)
            .ok_or_else(|| "failed to create offline speaker diarization".to_string())?;

        let result = diarizer
            .process(samples)
            .ok_or_else(|| "diarization processing failed".to_string())?;

        let turns: Vec<DiarizationTurn> = result
            .sort_by_start_time()
            .into_iter()
            .map(|seg| DiarizationTurn {
                start: f64::from(seg.start),
                end: f64::from(seg.end),
                speaker: format!("speaker_{:02}", seg.speaker),
            })
            .collect();

        let count = unique_speaker_count(&turns);
        Ok((turns, count))
    }
}

impl SherpaDiarizer {
    fn diarize_sync(
        &self,
        samples: &[f32],
        min_speakers: Option<u32>,
        max_speakers: Option<u32>,
    ) -> Result<Vec<DiarizationTurn>, String> {
        if min_speakers == Some(1) && max_speakers == Some(1) {
            let duration = samples.len() as f64 / 16_000.0;
            if duration <= 0.0 {
                return Ok(Vec::new());
            }
            return Ok(vec![DiarizationTurn {
                start: 0.0,
                end: duration,
                speaker: "speaker_00".to_owned(),
            }]);
        }
        match (min_speakers, max_speakers) {
            // No bounds: one fully automatic pass.
            (None, None) => Ok(self.run(samples, -1)?.0),
            // Equal bounds: one fixed-target pass.
            (Some(n), Some(m)) if n == m => {
                let target = i32::try_from(n)
                    .map_err(|_| "speaker count exceeds supported range".to_string())?;
                Ok(self.run(samples, target)?.0)
            }
            // Ranged bounds: auto pass first, then a single constrained
            // re-pass only if the auto count violates a bound.
            (min, max) => {
                cluster_constrained(|num_clusters| self.run(samples, num_clusters), min, max)
            }
        }
    }
}

#[async_trait]
impl Diarizer for SherpaDiarizer {
    async fn diarize(
        &self,
        samples: Vec<f32>,
        _sample_rate: u32,
        min_speakers: Option<u32>,
        max_speakers: Option<u32>,
    ) -> Result<Vec<DiarizationTurn>, String> {
        let config = self.config.clone();
        tokio::task::spawn_blocking(move || {
            let diarizer = SherpaDiarizer::new(config);
            diarizer.diarize_sync(&samples, min_speakers, max_speakers)
        })
        .await
        .map_err(|error| format!("diarization task failed: {error}"))?
    }
}

/// Adapts a pluggable backend to the service diarizer interface.
pub struct BackendDiarizer {
    backend: Arc<dyn DiarizationBackend>,
}

impl BackendDiarizer {
    /// Wraps a diarization backend.
    #[must_use]
    pub fn new(backend: Arc<dyn DiarizationBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl Diarizer for BackendDiarizer {
    async fn diarize(
        &self,
        samples: Vec<f32>,
        sample_rate: u32,
        min_speakers: Option<u32>,
        max_speakers: Option<u32>,
    ) -> Result<Vec<DiarizationTurn>, String> {
        let wav = encode_wav(&samples, sample_rate)?;
        let policy = TranscribePolicy {
            min_speakers,
            max_speakers,
            ..TranscribePolicy::default()
        };
        let output = self
            .backend
            .diarize(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &policy,
            )
            .await
            .map_err(|error| error.to_string())?;
        Ok(output.turns.into_iter().map(turn_to_service).collect())
    }
}

/// Adapts a pluggable backend to the service embedding interface.
pub struct BackendSpeakerEmbedder {
    backend: Arc<dyn DiarizationBackend>,
}

impl BackendSpeakerEmbedder {
    /// Wraps a diarization backend.
    #[must_use]
    pub fn new(backend: Arc<dyn DiarizationBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl SpeakerEmbedder for BackendSpeakerEmbedder {
    async fn embed(&self, samples: &[f32], sample_rate: u32) -> Result<Vec<f32>, String> {
        let wav = encode_wav(samples, sample_rate)?;
        self.backend
            .embed(AudioInput {
                bytes: &wav,
                media_type: "audio/wav",
            })
            .await
            .map_err(|error| error.to_string())
    }
}

fn turn_to_service(turn: BackendTurn) -> DiarizationTurn {
    DiarizationTurn {
        start: turn.start_ms as f64 / 1000.0,
        end: turn.end_ms as f64 / 1000.0,
        speaker: turn.speaker,
    }
}

fn encode_wav(samples: &[f32], sample_rate: u32) -> Result<Vec<u8>, String> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut bytes = Vec::new();
    let mut writer = hound::WavWriter::new(Cursor::new(&mut bytes), spec)
        .map_err(|error| format!("cannot encode wav: {error}"))?;
    for sample in samples {
        let value = (sample.clamp(-1.0, 1.0) * 32767.0) as i16;
        writer
            .write_sample(value)
            .map_err(|error| format!("cannot encode wav: {error}"))?;
    }
    writer
        .finalize()
        .map_err(|error| format!("cannot encode wav: {error}"))?;
    Ok(bytes)
}

/// Mock diarizer that returns fixed turns for testing.
#[derive(Debug, Clone, Default)]
pub struct MockDiarizer;

#[async_trait]
impl Diarizer for MockDiarizer {
    async fn diarize(
        &self,
        _samples: Vec<f32>,
        _sample_rate: u32,
        _min_speakers: Option<u32>,
        _max_speakers: Option<u32>,
    ) -> Result<Vec<DiarizationTurn>, String> {
        Ok(vec![
            DiarizationTurn {
                start: 0.0,
                end: 1.0,
                speaker: "speaker_00".to_string(),
            },
            DiarizationTurn {
                start: 1.0,
                end: 2.0,
                speaker: "speaker_01".to_string(),
            },
        ])
    }
}

/// Decode WAV bytes into mono f32 samples and the original sample rate.
///
/// # Errors
///
/// Returns an error string if the WAV header is invalid, the format is
/// unsupported, or sample decoding fails.
pub fn decode_wav(bytes: &[u8]) -> Result<(Vec<f32>, i32), String> {
    let mut reader =
        hound::WavReader::new(Cursor::new(bytes)).map_err(|e| format!("invalid wav: {e}"))?;
    let spec = reader.spec();
    let sample_rate = spec.sample_rate;
    let channels = spec.channels;

    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Int => {
            let max = f32::from(i16::MAX);
            reader
                .samples::<i16>()
                .map(|s| s.map(|v| f32::from(v) / max))
                .collect::<Result<Vec<f32>, _>>()
                .map_err(|e| format!("wav sample decode error: {e}"))?
        }
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .collect::<Result<Vec<f32>, _>>()
            .map_err(|e| format!("wav sample decode error: {e}"))?,
    };

    let mono = if channels > 1 {
        samples
            .chunks(usize::from(channels))
            .map(|chunk| chunk.iter().sum::<f32>() / f32::from(channels))
            .collect()
    } else {
        samples
    };

    let rate =
        i32::try_from(sample_rate).map_err(|_| "sample rate exceeds i32 range".to_string())?;
    Ok((mono, rate))
}

async fn decode_audio_16k(bytes: &[u8]) -> Result<Vec<f32>, (StatusCode, String)> {
    let samples = decode_pcm16k(bytes, "audio/*")
        .await
        .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
    let max = f32::from(i16::MAX);
    Ok(samples
        .into_iter()
        .map(|sample| f32::from(sample) / max)
        .collect())
}

/// Health check handler.
#[tracing::instrument]
pub async fn health() -> (StatusCode, &'static str) {
    (StatusCode::OK, "ok")
}

/// Response body returned by `POST /embed`.
#[derive(Debug, Clone, Serialize)]
pub struct EmbedResponse {
    /// Speaker embedding vector.
    pub embedding: Vec<f32>,
    /// Versioned model usage report.
    pub usage: ModelUsageReport,
}

fn tracker(operation: &str, model: &str) -> std::sync::Arc<sap_telemetry::UsageTracker> {
    sap_telemetry::usage::service_tracker(
        format!("{operation}:{model}"),
        sap_telemetry::usage::env_uses_gpu(false),
        BatchBasis::AudioSeconds,
    )
}

fn failed_report(operation: &str, model: &str) -> ModelUsageReport {
    ModelUsageReport::estimate(
        operation,
        model,
        None,
        0.0,
        0.0,
        MeasurementOutcome::Failed,
        Some("invalid_request"),
    )
}

fn error_response(
    operation: &str,
    model: &str,
    status: StatusCode,
    error: impl Into<String>,
) -> (StatusCode, Json<ErrorResponse>) {
    (
        status,
        Json(ErrorResponse {
            error: error.into(),
            usage: failed_report(operation, model),
        }),
    )
}

/// Extract a speaker embedding from encoded audio.
#[tracing::instrument(skip(state, body))]
#[allow(clippy::result_large_err)]
pub async fn embed(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Json<EmbedResponse>, (StatusCode, Json<ErrorResponse>)> {
    const MODEL: &str = "3dspeaker-embedding";
    let samples = decode_audio_16k(&body)
        .await
        .map_err(|(status, error)| error_response("embed", MODEL, status, error))?;
    let started = std::time::Instant::now();
    let samples_u32 = u32::try_from(samples.len()).unwrap_or(u32::MAX);
    let audio_seconds = Some(f64::from(samples_u32) / 16_000.0);
    let tracker = tracker("embed", MODEL);
    let ticket = tracker.begin(f64::from(samples_u32).max(1.0) / 16_000.0, 0.0);
    let embedding = match state.embedder.embed(&samples, 16_000).await {
        Ok(embedding) => {
            let report = tracker.finish(
                ticket,
                "embed",
                MODEL,
                None,
                audio_seconds,
                None,
                MeasurementOutcome::Succeeded,
                None,
            );
            sap_telemetry::model_call::record_server_operation_report(
                "embed",
                MODEL,
                started.elapsed(),
                audio_seconds,
                None,
                report.clone(),
            );
            (embedding, report)
        }
        Err(error) => {
            let report = tracker.finish(
                ticket,
                "embed",
                MODEL,
                None,
                audio_seconds,
                None,
                MeasurementOutcome::Failed,
                Some("model_error"),
            );
            sap_telemetry::model_call::record_server_operation_report(
                "embed",
                MODEL,
                started.elapsed(),
                audio_seconds,
                Some("model_error"),
                report.clone(),
            );
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error,
                    usage: report,
                }),
            ));
        }
    };
    let (embedding, usage) = embedding;
    Ok(Json(EmbedResponse { embedding, usage }))
}

/// Diarize handler.
#[tracing::instrument(skip(state, headers, body))]
#[allow(clippy::result_large_err)]
pub async fn diarize(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<DiarizeResponse>, (StatusCode, Json<ErrorResponse>)> {
    const MODEL: &str = "onnx-diarization";
    let min_speakers = headers
        .get("X-Min-Speakers")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u32>().ok());
    let max_speakers = headers
        .get("X-Max-Speakers")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u32>().ok());

    let samples = decode_audio_16k(&body)
        .await
        .map_err(|(status, error)| error_response("diarize", MODEL, status, error))?;
    let started = std::time::Instant::now();
    let samples_u32 = u32::try_from(samples.len()).unwrap_or(u32::MAX);
    let audio_seconds = Some(f64::from(samples_u32) / 16_000.0);
    let tracker = tracker("diarize", MODEL);
    let ticket = tracker.begin(f64::from(samples_u32).max(1.0) / 16_000.0, 0.0);
    if min_speakers == Some(1) && max_speakers == Some(1) {
        let duration = samples.len() as f64 / 16_000.0;
        let turns = if duration <= 0.0 {
            Vec::new()
        } else {
            vec![DiarizationTurn {
                start: 0.0,
                end: duration,
                speaker: "speaker_00".to_owned(),
            }]
        };
        let report = tracker.finish(
            ticket,
            "diarize",
            MODEL,
            None,
            audio_seconds,
            None,
            MeasurementOutcome::Succeeded,
            None,
        );
        sap_telemetry::model_call::record_server_operation_report(
            "diarize",
            MODEL,
            started.elapsed(),
            audio_seconds,
            None,
            report.clone(),
        );
        return Ok(Json(DiarizeResponse {
            turns,
            usage: report,
        }));
    }

    let turns = match state
        .diarizer
        .diarize(samples, 16_000, min_speakers, max_speakers)
        .await
    {
        Ok(turns) => {
            let report = tracker.finish(
                ticket,
                "diarize",
                MODEL,
                None,
                audio_seconds,
                None,
                MeasurementOutcome::Succeeded,
                None,
            );
            sap_telemetry::model_call::record_server_operation_report(
                "diarize",
                MODEL,
                started.elapsed(),
                audio_seconds,
                None,
                report.clone(),
            );
            (turns, report)
        }
        Err(error) => {
            let report = tracker.finish(
                ticket,
                "diarize",
                MODEL,
                None,
                audio_seconds,
                None,
                MeasurementOutcome::Failed,
                Some("model_error"),
            );
            sap_telemetry::model_call::record_server_operation_report(
                "diarize",
                MODEL,
                started.elapsed(),
                audio_seconds,
                Some("model_error"),
                report.clone(),
            );
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error,
                    usage: report,
                }),
            ));
        }
    };
    let (turns, usage) = turns;
    Ok(Json(DiarizeResponse { turns, usage }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;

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

    #[async_trait]
    impl SpeakerEmbedder for MockEmbedder {
        async fn embed(&self, _samples: &[f32], _sample_rate: u32) -> Result<Vec<f32>, String> {
            Ok(vec![0.5, 0.25, 0.125])
        }
    }

    fn state(diarizer: Arc<dyn Diarizer>) -> AppState {
        AppState {
            diarizer,
            embedder: Arc::new(MockEmbedder),
        }
    }

    fn make_silence_wav(seconds: u32) -> Vec<u8> {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut buf = Vec::new();
        {
            let mut writer = hound::WavWriter::new(Cursor::new(&mut buf), spec).unwrap();
            for _ in 0..(seconds * 16_000) {
                writer.write_sample(0_i16).unwrap();
            }
            writer.finalize().unwrap();
        }
        buf
    }

    #[test]
    fn audio_body_limit_fits_three_hour_pcm16_wav() {
        let three_hours = 3 * 60 * 60 * 16_000 * 2;
        assert!(MAX_AUDIO_BODY_BYTES > three_hours + 44);
    }

    #[tokio::test]
    async fn router_accepts_bodies_over_two_megabytes_for_diarize_and_embed() {
        use axum::http::Request;
        use tower::ServiceExt;

        let app = router(state(Arc::new(MockDiarizer)), None);
        let wav = make_silence_wav(120);
        assert!(wav.len() > 2 * 1024 * 1024);
        for path in ["/diarize", "/embed"] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(path)
                        .body(axum::body::Body::from(wav.clone()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "path {path}");
        }
    }

    #[tokio::test]
    async fn diarize_resamples_48khz_wav_to_16khz_for_diarizer() {
        struct SampleRecorder {
            samples: std::sync::Mutex<Option<Vec<f32>>>,
        }

        #[async_trait]
        impl Diarizer for SampleRecorder {
            async fn diarize(
                &self,
                samples: Vec<f32>,
                _sample_rate: u32,
                _min_speakers: Option<u32>,
                _max_speakers: Option<u32>,
            ) -> Result<Vec<DiarizationTurn>, String> {
                *self.samples.lock().unwrap() = Some(samples);
                Ok(Vec::new())
            }
        }

        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut wav = Vec::new();
        {
            let mut writer = hound::WavWriter::new(Cursor::new(&mut wav), spec).unwrap();
            for _ in 0..48_000 {
                writer.write_sample(0_i16).unwrap();
            }
            writer.finalize().unwrap();
        }
        let recorder = Arc::new(SampleRecorder {
            samples: std::sync::Mutex::new(None),
        });
        let _ = diarize(
            State(state(recorder.clone())),
            HeaderMap::new(),
            Bytes::from(wav),
        )
        .await
        .unwrap();
        let len = recorder.samples.lock().unwrap().as_ref().unwrap().len();
        assert!(
            (i64::try_from(len).unwrap() - 16_000).abs() <= 100,
            "diarizer received {len} samples"
        );
    }

    #[tokio::test]
    async fn diarize_accepts_webm_opus_audio() {
        const WEBM_OPUS: &[u8] =
            include_bytes!("../../../crates/sap-processing/tests/fixtures/tone.webm");
        let state = state(Arc::new(MockDiarizer));
        let response = diarize(
            State(state),
            HeaderMap::new(),
            Bytes::from_static(WEBM_OPUS),
        )
        .await
        .unwrap();
        assert_eq!(response.0.turns.len(), 2);
    }

    #[tokio::test]
    async fn embed_returns_vector_from_mock() {
        let state = state(Arc::new(MockDiarizer));
        let response = embed(State(state), Bytes::from(make_test_wav()))
            .await
            .unwrap();
        assert_eq!(response.0.embedding, vec![0.5, 0.25, 0.125]);
    }

    #[test]
    fn decode_wav_returns_samples_and_rate() {
        let wav = make_test_wav();
        let (samples, rate) = decode_wav(&wav).unwrap();
        assert_eq!(rate, 16_000);
        assert_eq!(samples.len(), 16_000);
    }

    #[tokio::test]
    async fn diarize_with_mock_returns_turns() {
        let state = state(Arc::new(MockDiarizer));
        let wav = make_test_wav();
        let response = diarize(State(state), HeaderMap::new(), Bytes::from(wav))
            .await
            .unwrap();
        assert_eq!(response.0.turns.len(), 2);
        assert_eq!(response.0.usage.contract_version, 1);
        assert_eq!(response.0.usage.operation, "diarize");
        assert_eq!(response.0.turns[0].speaker, "speaker_00");
        assert_eq!(response.0.turns[1].speaker, "speaker_01");
    }

    struct RecordingDiarizer {
        seen: std::sync::Mutex<Option<(Option<u32>, Option<u32>)>>,
    }

    #[async_trait]
    impl Diarizer for RecordingDiarizer {
        async fn diarize(
            &self,
            _samples: Vec<f32>,
            _sample_rate: u32,
            min_speakers: Option<u32>,
            max_speakers: Option<u32>,
        ) -> Result<Vec<DiarizationTurn>, String> {
            *self.seen.lock().unwrap() = Some((min_speakers, max_speakers));
            Ok(vec![])
        }
    }

    #[tokio::test]
    async fn diarize_short_circuits_known_single_speaker_audio() {
        let state = state(Arc::new(MockDiarizer));
        let wav = make_test_wav();
        let mut headers = HeaderMap::new();
        headers.insert("X-Min-Speakers", "1".parse().unwrap());
        headers.insert("X-Max-Speakers", "1".parse().unwrap());
        let response = diarize(State(state), headers, Bytes::from(wav))
            .await
            .unwrap();
        assert_eq!(response.0.turns.len(), 1);
        assert_eq!(response.0.turns[0].speaker, "speaker_00");
        assert_eq!(response.0.turns[0].start, 0.0);
        assert!((response.0.turns[0].end - 1.0).abs() < 0.001);
    }

    #[test]
    fn sherpa_single_speaker_short_circuit_uses_audio_duration() {
        let diarizer = SherpaDiarizer::new(Default::default());
        let turns = diarizer
            .diarize_sync(&vec![0.0; 16_000], Some(1), Some(1))
            .unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].speaker, "speaker_00");
        assert!((turns[0].end - 1.0).abs() < 0.001);
        assert!(
            diarizer
                .diarize_sync(&[], Some(1), Some(1))
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn diarize_forwards_parsed_bounds_to_diarizer() {
        let recorder = Arc::new(RecordingDiarizer {
            seen: std::sync::Mutex::new(None),
        });
        let state = state(recorder.clone());
        let mut headers = HeaderMap::new();
        headers.insert("X-Min-Speakers", "2".parse().unwrap());
        headers.insert("X-Max-Speakers", "4".parse().unwrap());
        let wav = make_test_wav();
        let _ = diarize(State(state), headers, Bytes::from(wav)).await;
        assert_eq!(*recorder.seen.lock().unwrap(), Some((Some(2), Some(4))));
    }

    #[tokio::test]
    async fn diarize_ignores_missing_bounds() {
        let recorder = Arc::new(RecordingDiarizer {
            seen: std::sync::Mutex::new(None),
        });
        let state = state(recorder.clone());
        let wav = make_test_wav();
        let _ = diarize(State(state), HeaderMap::new(), Bytes::from(wav)).await;
        assert_eq!(*recorder.seen.lock().unwrap(), Some((None, None)));
    }

    #[tokio::test]
    async fn require_bearer_enforces_configured_token() {
        use axum::{Router, http::Request, middleware, routing::post};
        use tower::ServiceExt;

        let protected = Router::new()
            .route("/diarize", post(diarize))
            .route_layer(middleware::from_fn_with_state(
                Some("secret".to_string()),
                require_bearer,
            ))
            .with_state(state(Arc::new(MockDiarizer)));
        let open = Router::new()
            .route("/diarize", post(diarize))
            .route_layer(middleware::from_fn_with_state(None, require_bearer))
            .with_state(state(Arc::new(MockDiarizer)));
        let wav = make_test_wav();

        let missing = protected
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/diarize")
                    .body(axum::body::Body::from(wav.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);

        let wrong = protected
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/diarize")
                    .header("Authorization", "Bearer wrong")
                    .body(axum::body::Body::from(wav.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);

        let accepted = protected
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/diarize")
                    .header("Authorization", "Bearer secret")
                    .body(axum::body::Body::from(wav.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(accepted.status(), StatusCode::OK);

        let unconfigured = open
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/diarize")
                    .body(axum::body::Body::from(wav))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unconfigured.status(), StatusCode::OK);
    }
}
