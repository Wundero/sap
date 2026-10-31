//! HTTP route handlers and router construction.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{Stream, StreamExt};
use serde::Deserialize;
use tower_http::trace::TraceLayer;

use sap_core::usage::{UsageAccumulator, UsageContext, UsageStatus};
use sap_usage::{EventType, UsageEvent, UsageRecorder};
use tracing::Instrument;

use crate::cancel::CancellationRegistry;
use crate::config::TtsGatewayConfig;
use crate::conversation::{self, ConversationError, RedisConversationSink};
use crate::error::GatewayError;
use crate::lid;
use crate::route::{self, Tier};
use crate::voices::VoiceCatalog;

/// Shared application state passed to all handlers via [`axum::extract::State`].
pub struct AppState {
    /// TTS gateway configuration.
    pub config: TtsGatewayConfig,
    /// Shared HTTP client for upstream model services.
    pub http: reqwest::Client,
    /// Voice preset catalog.
    pub voices: Arc<VoiceCatalog>,
    /// In-flight cancellation registry.
    pub cancels: Arc<CancellationRegistry>,
    /// Redis connection manager; `None` disables conversation-attached delivery.
    pub redis: Option<redis::aio::ConnectionManager>,
    /// Optional usage-event recorder; `None` disables persistence.
    pub usage_recorder: Option<Arc<UsageRecorder>>,
}

/// Request body for `POST /v1/tts/stream`.
///
/// Unknown fields are rejected at the boundary — notably `reference_audio`,
/// which would otherwise enable voice cloning (an explicit non-goal).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TtsStreamRequest {
    /// Text to synthesize.
    pub text: String,
    /// Optional language override; skips detection when present.
    #[serde(default)]
    pub language: Option<String>,
    /// Preset voice id to use.
    pub voice: String,
    /// Optional conversation id for conversation-attached delivery.
    #[serde(default)]
    pub conversation_id: Option<String>,
    /// Caller-supplied grouping identifier for usage metrics.
    #[serde(default)]
    pub external_id: Option<String>,
    /// Caller-supplied JSON metadata for usage metrics.
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
}

/// Build the router with all routes, the trace layer, and the shared state.
pub fn create_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/v1/tts/stream", post(tts_stream))
        .route("/v1/tts/stream/:tts_request_id/cancel", post(cancel_tts))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Liveness probe.
async fn health() -> impl IntoResponse {
    (StatusCode::OK, Json(serde_json::json!({ "status": "ok" })))
}

/// Handle a synthesis request: validate, route, then stream or relay audio.
async fn tts_stream(
    State(state): State<Arc<AppState>>,
    Json(req): Json<TtsStreamRequest>,
) -> Result<Response, GatewayError> {
    let tts_request_id = uuid::Uuid::new_v4().to_string();
    let ctx = UsageContext {
        external_id: req.external_id.clone(),
        metadata: req.metadata.clone(),
    };
    let span = sap_otel::span("tts", &tts_request_id, &ctx);
    tts_stream_inner(state, req, tts_request_id, ctx)
        .instrument(span)
        .await
}

async fn tts_stream_inner(
    state: Arc<AppState>,
    req: TtsStreamRequest,
    tts_request_id: String,
    ctx: UsageContext,
) -> Result<Response, GatewayError> {
    if req.text.trim().is_empty() {
        return Err(GatewayError::BadRequest("text must not be empty".into()));
    }

    let Some(lang) = lid::resolve_language(&req.text, req.language.as_deref()) else {
        return Err(GatewayError::BadRequest(
            "could not determine language".into(),
        ));
    };

    let tier = route::select_tier(&lang).map_err(|_| {
        GatewayError::BadRequest(format!(
            "language not supported by either configured model: {lang}"
        ))
    })?;

    let preset = state
        .voices
        .resolve(&req.voice, tier)
        .map_err(|e| GatewayError::BadRequest(e.to_string()))?;

    let cancel = state.cancels.register(&tts_request_id).await;

    tracing::info!(%tts_request_id, tier = ?tier, %lang, %preset, "routing TTS synthesis");

    let upstream = match open_speech_stream(&state, tier, preset, &lang, &req.text).await {
        Ok(stream) => stream,
        Err(e) => {
            state.cancels.remove(&tts_request_id).await;
            return Err(e);
        }
    };

    match req.conversation_id {
        None => standalone_response(state, tts_request_id, ctx, upstream, cancel),
        Some(conversation_id) => {
            conversation_response(
                state,
                tts_request_id,
                ctx,
                conversation_id,
                upstream,
                cancel,
            )
            .await
        }
    }
}

/// Open the upstream speech stream, mapping failures to [`GatewayError::Upstream`].
async fn open_speech_stream(
    state: &Arc<AppState>,
    tier: Tier,
    preset: &str,
    lang: &str,
    text: &str,
) -> Result<Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>, GatewayError> {
    let base = match tier {
        Tier::Primary => state.config.tts_primary_url.as_str(),
        Tier::Fallback => state.config.tts_fallback_url.as_str(),
    };
    let url = format!("{base}/v1/audio/speech");
    let payload = serde_json::json!({
        "input": text,
        "language": lang,
        "voice": preset,
        "response_format": "wav",
        "stream": true,
    });

    let response = state
        .http
        .post(&url)
        .json(&payload)
        .send()
        .await
        .map_err(|e| GatewayError::Upstream(e.to_string()))?;

    let status = response.status();
    if !status.is_success() {
        return Err(GatewayError::Upstream(format!(
            "upstream returned HTTP {status}"
        )));
    }

    Ok(Box::pin(response.bytes_stream()))
}

/// Build the standalone (direct) streaming response.
///
/// Returns `202 Accepted` with an `x-tts-request-id` header and the audio bytes
/// as the chunked response body — the PRD's "return id then stream" is resolved
/// this way: the id arrives immediately in the status line and headers, while
/// the body streams the synthesized audio.
fn standalone_response(
    state: Arc<AppState>,
    tts_request_id: String,
    ctx: UsageContext,
    upstream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    cancel: tokio::sync::watch::Receiver<bool>,
) -> Result<Response, GatewayError> {
    let body = Body::from_stream(CancellableAudio {
        inner: upstream,
        cancel,
        registry: state.cancels.clone(),
        id: tts_request_id.clone(),
        meter: AudioMeter::new(),
        ctx,
        recorder: state.usage_recorder.clone(),
        finished: false,
    });
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::ACCEPTED;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/wav"));
    response.headers_mut().insert(
        "x-tts-request-id",
        HeaderValue::from_str(&tts_request_id).expect("uuid is a valid header value"),
    );
    Ok(response)
}

/// Relay audio into a conversation's client-stream via a spawned delivery task.
async fn conversation_response(
    state: Arc<AppState>,
    tts_request_id: String,
    ctx: UsageContext,
    conversation_id: String,
    upstream: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    cancel: tokio::sync::watch::Receiver<bool>,
) -> Result<Response, GatewayError> {
    let Some(conn) = state.redis.clone() else {
        state.cancels.remove(&tts_request_id).await;
        return Err(GatewayError::ServiceUnavailable(
            "conversation delivery unavailable".into(),
        ));
    };

    let sink = RedisConversationSink::new(conn, &conversation_id);
    let cancels = state.cancels.clone();
    let id = tts_request_id.clone();
    let recorder = state.usage_recorder.clone();
    let meter = Arc::new(std::sync::Mutex::new(AudioMeter::new()));

    // Convert upstream results into owned byte chunks; skip (and log) upstream
    // errors, stopping delivery once the stream ends or cancellation fires.
    let chunks = upstream.filter_map({
        let meter = Arc::clone(&meter);
        move |r| {
            let meter = Arc::clone(&meter);
            async move {
                match r {
                    Ok(bytes) => {
                        meter.lock().expect("audio meter lock").observe(&bytes);
                        Some(bytes.to_vec())
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "upstream audio stream error");
                        None
                    }
                }
            }
        }
    });

    tokio::spawn(async move {
        let result = conversation::deliver_audio(&sink, chunks, cancel).await;
        cancels.remove(&id).await;
        let status = match result {
            Ok(()) => UsageStatus::Completed,
            Err(ConversationError::Cancelled) => UsageStatus::Cancelled,
            Err(ConversationError::Send(_)) => UsageStatus::Failed,
        };
        let meter = meter.lock().expect("audio meter lock").clone();
        finalize_tts_usage(&id, &ctx, &meter, status, recorder.as_ref()).await;
    });

    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "tts_request_id": tts_request_id })),
    )
        .into_response())
}

/// Cancel an in-flight synthesis request.
async fn cancel_tts(
    State(state): State<Arc<AppState>>,
    Path(tts_request_id): Path<String>,
) -> impl IntoResponse {
    if state.cancels.cancel(&tts_request_id).await {
        (
            StatusCode::OK,
            Json(serde_json::json!({ "status": "cancelled" })),
        )
            .into_response()
    } else {
        GatewayError::NotFound(format!("unknown tts_request_id: {tts_request_id}")).into_response()
    }
}

/// A cancellable byte stream proxying upstream audio chunks.
///
/// Returns `None` (ending the body) as soon as cancellation is observed, and
/// removes its registry entry on drop.
pub struct CancellableAudio {
    inner: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    cancel: tokio::sync::watch::Receiver<bool>,
    registry: Arc<CancellationRegistry>,
    id: String,
    meter: AudioMeter,
    ctx: UsageContext,
    recorder: Option<Arc<UsageRecorder>>,
    finished: bool,
}

impl Stream for CancellableAudio {
    type Item = Result<Bytes, reqwest::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if *this.cancel.borrow() {
            return Poll::Ready(None);
        }
        match this.inner.as_mut().poll_next(cx) {
            Poll::Ready(Some(Ok(bytes))) => {
                this.meter.observe(&bytes);
                Poll::Ready(Some(Ok(bytes)))
            }
            Poll::Ready(Some(Err(error))) => Poll::Ready(Some(Err(error))),
            Poll::Ready(None) => {
                this.finished = true;
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for CancellableAudio {
    fn drop(&mut self) {
        let registry = self.registry.clone();
        let id = self.id.clone();
        let ctx = self.ctx.clone();
        let meter = self.meter.clone();
        let recorder = self.recorder.clone();
        let cancelled = *self.cancel.borrow();
        let finished = self.finished;
        tokio::spawn(async move {
            registry.remove(&id).await;
            let status = if cancelled || !finished {
                UsageStatus::Cancelled
            } else {
                UsageStatus::Completed
            };
            finalize_tts_usage(&id, &ctx, &meter, status, recorder.as_ref()).await;
        });
    }
}

#[derive(Clone)]
struct AudioMeter {
    bytes: u64,
    byte_rate: Option<u32>,
    started: Instant,
}

impl AudioMeter {
    fn new() -> Self {
        Self {
            bytes: 0,
            byte_rate: None,
            started: Instant::now(),
        }
    }

    fn observe(&mut self, chunk: &[u8]) {
        self.bytes += u64::try_from(chunk.len()).unwrap_or(u64::MAX);
        if self.byte_rate.is_none() {
            self.byte_rate = wav_byte_rate(chunk);
        }
    }

    fn audio_seconds(&self) -> f64 {
        match self.byte_rate {
            Some(rate) if rate > 0 => self.bytes as f64 / f64::from(rate),
            _ => 0.0,
        }
    }

    fn audio_bytes(&self) -> u64 {
        self.bytes
    }

    fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

fn wav_byte_rate(bytes: &[u8]) -> Option<u32> {
    if bytes.len() >= 28 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        Some(u32::from_le_bytes([
            bytes[24], bytes[25], bytes[26], bytes[27],
        ]))
    } else {
        None
    }
}

async fn finalize_tts_usage(
    tts_request_id: &str,
    ctx: &UsageContext,
    meter: &AudioMeter,
    status: UsageStatus,
    recorder: Option<&Arc<UsageRecorder>>,
) {
    let audio_seconds = meter.audio_seconds();
    let audio_bytes = meter.audio_bytes();
    let elapsed = meter.elapsed();

    let otel = sap_otel::usage_meter();
    otel.record_model(
        tts_request_id,
        ctx,
        "tts",
        "",
        audio_seconds,
        audio_bytes,
        elapsed,
    );
    if status == UsageStatus::Failed {
        otel.record_failure(tts_request_id, ctx);
    }

    let Some(recorder) = recorder else {
        return;
    };
    let Ok(run_id) = uuid::Uuid::parse_str(tts_request_id) else {
        return;
    };
    let mut acc = UsageAccumulator::default();
    acc.record_model("tts", "", audio_seconds, audio_bytes, elapsed);
    acc.status = status;
    let event = UsageEvent::from_accumulator(run_id, EventType::Tts, ctx, &acc, elapsed);
    let _ = recorder.record(&event).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_state() -> Arc<AppState> {
        Arc::new(AppState {
            config: TtsGatewayConfig {
                port: 3120,
                redis_url: "redis://127.0.0.1:6379".into(),
                shared_volume_path: "/tmp/sap-audio".into(),
                tts_primary_url: "http://127.0.0.1:8010".into(),
                tts_fallback_url: "http://127.0.0.1:8011".into(),
                voices_path: "voices.toml".into(),
                upstream_timeout_seconds: 120,
            },
            http: reqwest::Client::new(),
            voices: Arc::new(VoiceCatalog::placeholder()),
            cancels: Arc::new(CancellationRegistry::new()),
            redis: None,
            usage_recorder: None,
        })
    }

    async fn send(app: Router, req: axum::http::Request<Body>) -> (StatusCode, serde_json::Value) {
        use tower::util::ServiceExt;
        let resp = app.oneshot(req).await.unwrap();
        let status = resp.status();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let json = serde_json::from_slice(&body).unwrap_or_else(|_| serde_json::json!({}));
        (status, json)
    }

    fn post_json(uri: &str, body: &str) -> axum::http::Request<Body> {
        axum::http::Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    #[tokio::test]
    async fn health_returns_ok() {
        let app = create_router(test_state());
        let req = axum::http::Request::builder()
            .uri("/health")
            .body(Body::empty())
            .unwrap();
        let (status, body) = send(app, req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], "ok");
    }

    #[tokio::test]
    async fn reference_audio_rejected() {
        let app = create_router(test_state());
        let req = post_json(
            "/v1/tts/stream",
            r#"{"text":"hello","voice":"agent-default","reference_audio":"base64..."}"#,
        );
        let (status, _) = send(app, req).await;
        assert!(status.is_client_error(), "expected 4xx, got {status}");
    }

    #[tokio::test]
    async fn unknown_voice_returns_400() {
        let app = create_router(test_state());
        let req = post_json(
            "/v1/tts/stream",
            r#"{"text":"Hello, how are you today?","voice":"not-a-voice"}"#,
        );
        let (status, body) = send(app, req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("unknown voice id"));
    }

    #[tokio::test]
    async fn unsupported_language_override_returns_400() {
        let app = create_router(test_state());
        let req = post_json(
            "/v1/tts/stream",
            r#"{"text":"some text","language":"xx","voice":"agent-default"}"#,
        );
        let (status, body) = send(app, req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("language not supported")
        );
    }

    #[tokio::test]
    async fn empty_text_returns_400() {
        let app = create_router(test_state());
        let req = post_json(
            "/v1/tts/stream",
            r#"{"text":"   ","voice":"agent-default"}"#,
        );
        let (status, _) = send(app, req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn cancel_unknown_id_returns_404() {
        let app = create_router(test_state());
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/tts/stream/does-not-exist/cancel")
            .body(Body::empty())
            .unwrap();
        let (status, _) = send(app, req).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
