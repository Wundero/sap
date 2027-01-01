//! Stateful WebSocket streaming ASR endpoint for FastConformer-TDT models.
//!
//! The protocol is shared with `sap-processing`'s streaming client: clients
//! send raw 16 kHz mono `i16` little-endian PCM binary chunks, and the server
//! answers each chunk with zero or more JSON events followed by an `ack`.
//! A text message `{"type":"finish"}` flushes the model and closes the stream.

use std::sync::Arc;

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Router, middleware};
use futures_util::SinkExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sherpa_onnx::{OnlineRecognizer, OnlineRecognizerConfig, OnlineStream};

use onnx_parakeet::handler::require_bearer;
use sap_telemetry::measurement::MeasurementOutcome;
use sap_telemetry::usage::{BatchBasis, ModelUsageReport, StreamingUsage};

/// Event emitted by a streaming recognition session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    /// Cumulative hypothesis for the current turn.
    Partial {
        /// Text recognized so far.
        text: String,
    },
    /// Final hypothesis for the current turn.
    Final {
        /// Final text.
        text: String,
        /// Detected or requested language when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
    },
    /// Turn boundary; the next partial starts a fresh turn.
    TurnEnd,
}

/// One stateful recognition stream.
pub trait StreamSession: Send {
    /// Feeds one chunk of normalized PCM and returns emitted events.
    fn accept_pcm(&mut self, samples: &[f32], sample_rate: i32)
    -> Result<Vec<StreamEvent>, String>;

    /// Marks end of input and returns final events.
    fn finish(&mut self) -> Result<Vec<StreamEvent>, String>;
}

/// Factory for independent streaming recognition sessions.
pub trait StreamEngine: Send + Sync {
    /// Creates a new independent stream carrying its own decoder state.
    fn create_stream(&self) -> Result<Box<dyn StreamSession>, String>;
}

/// sherpa-onnx online recognizer engine for streaming FastConformer-TDT models.
pub struct SherpaOnlineEngine {
    recognizer: Arc<OnlineRecognizer>,
}

impl SherpaOnlineEngine {
    /// Creates a shared online recognizer from config.
    ///
    /// # Errors
    ///
    /// Returns an error when the native recognizer cannot be created.
    pub fn create(config: &OnlineRecognizerConfig) -> Result<Self, String> {
        let recognizer = OnlineRecognizer::create(config)
            .ok_or_else(|| "failed to create sherpa-onnx OnlineRecognizer".to_owned())?;
        Ok(Self {
            recognizer: Arc::new(recognizer),
        })
    }
}

impl StreamEngine for SherpaOnlineEngine {
    fn create_stream(&self) -> Result<Box<dyn StreamSession>, String> {
        Ok(Box::new(SherpaOnlineSession {
            recognizer: Arc::clone(&self.recognizer),
            stream: self.recognizer.create_stream(),
            last_text: String::new(),
        }))
    }
}

struct SherpaOnlineSession {
    recognizer: Arc<OnlineRecognizer>,
    stream: OnlineStream,
    last_text: String,
}

impl StreamSession for SherpaOnlineSession {
    fn accept_pcm(
        &mut self,
        samples: &[f32],
        sample_rate: i32,
    ) -> Result<Vec<StreamEvent>, String> {
        self.stream.accept_waveform(sample_rate, samples);
        while self.recognizer.is_ready(&self.stream) {
            self.recognizer.decode(&self.stream);
        }
        let mut events = Vec::new();
        if self.recognizer.is_endpoint(&self.stream) {
            if let Some(result) = self.recognizer.get_result(&self.stream)
                && !result.text.trim().is_empty()
            {
                events.push(StreamEvent::Final {
                    text: result.text,
                    language: None,
                });
            }
            events.push(StreamEvent::TurnEnd);
            self.recognizer.reset(&self.stream);
            self.last_text.clear();
        } else if let Some(result) = self.recognizer.get_result(&self.stream) {
            let text = result.text.trim().to_owned();
            if !text.is_empty() && text != self.last_text {
                self.last_text.clone_from(&text);
                events.push(StreamEvent::Partial { text });
            }
        }
        Ok(events)
    }

    fn finish(&mut self) -> Result<Vec<StreamEvent>, String> {
        self.stream.input_finished();
        while self.recognizer.is_ready(&self.stream) {
            self.recognizer.decode(&self.stream);
        }
        let mut events = Vec::new();
        if let Some(result) = self.recognizer.get_result(&self.stream)
            && !result.text.trim().is_empty()
        {
            events.push(StreamEvent::Final {
                text: result.text,
                language: None,
            });
        }
        events.push(StreamEvent::TurnEnd);
        self.last_text.clear();
        Ok(events)
    }
}

/// Application state for the streaming endpoint.
#[derive(Clone)]
pub struct StreamState {
    /// Configured streaming engine, when a streaming model path was provided.
    pub engine: Option<Arc<dyn StreamEngine>>,
}

/// Builds the authenticated `/stream` router.
pub fn router(engine: Option<Arc<dyn StreamEngine>>, token: Option<String>) -> Router {
    Router::new()
        .route("/stream", get(ws_stream))
        .route_layer(middleware::from_fn_with_state(token, require_bearer))
        .with_state(StreamState { engine })
}

async fn ws_stream(
    State(state): State<StreamState>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let Some(engine) = state.engine else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "streaming model is not configured",
        )
            .into_response();
    };
    let language = headers
        .get("x-language")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let usage_stream = headers
        .get("x-sap-usage-stream")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| matches!(value.trim(), "1" | "true" | "events"));
    upgrade
        .on_upgrade(move |socket| handle_socket(socket, engine, language, usage_stream))
        .into_response()
}

fn merge_report(accumulator: &mut Option<ModelUsageReport>, report: ModelUsageReport) {
    if let Some(existing) = accumulator {
        existing.audio_seconds = match (existing.audio_seconds, report.audio_seconds) {
            (Some(a), Some(b)) => Some(a + b),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        existing.queue_seconds += report.queue_seconds;
        existing.gpu_seconds += report.gpu_seconds;
        existing.gpu_memory_gb_seconds += report.gpu_memory_gb_seconds;
        existing.cpu_seconds += report.cpu_seconds;
        existing.ram_gb_seconds += report.ram_gb_seconds;
        existing.machine_seconds += report.machine_seconds;
        existing.batch_size = existing.batch_size.max(report.batch_size);
        existing.ram_gb = existing.ram_gb.max(report.ram_gb);
        existing.gpu_memory_gb = existing.gpu_memory_gb.max(report.gpu_memory_gb);
        for (field, quality) in report.qualities {
            if quality == "estimated" {
                existing.qualities.insert(field, quality);
            }
        }
    } else {
        *accumulator = Some(report);
    }
}

fn flush_usage(
    accumulator: &mut Option<ModelUsageReport>,
    sequence: &mut u64,
    since_seconds: f64,
    final_report: bool,
) -> Option<Value> {
    let mut report = accumulator.take()?;
    report.contract_version = sap_telemetry::MODEL_USAGE_CONTRACT_VERSION;
    report.operation = "transcribe".into();
    report.model = "parakeet-tdt".into();
    report.streaming = Some(StreamingUsage {
        sequence: *sequence,
        since_seconds,
        final_report,
    });
    *sequence += 1;
    report.normalize();
    Some(json!({"type": "usage", "usage": report}))
}

async fn handle_socket(
    mut socket: WebSocket,
    engine: Arc<dyn StreamEngine>,
    language: Option<String>,
    usage_stream: bool,
) {
    let interval = std::env::var("SAP_USAGE_INTERVAL_SECONDS")
        .ok()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(5.0);
    let tracker = sap_telemetry::usage::service_tracker(
        "transcribe:parakeet-tdt:stream",
        sap_telemetry::usage::env_uses_gpu(false),
        BatchBasis::AudioSeconds,
    );
    let mut accumulator: Option<ModelUsageReport> = None;
    let mut sequence = 0_u64;
    let mut last_flush = std::time::Instant::now();
    let mut since_flush = std::time::Instant::now();
    let mut session = match engine.create_stream() {
        Ok(session) => session,
        Err(error) => {
            let _ = send_json(&mut socket, json!({"type": "error", "message": error})).await;
            let _ = socket.close().await;
            return;
        }
    };
    while let Some(message) = socket.recv().await {
        match message {
            Ok(Message::Binary(bytes)) => {
                let samples: Vec<f32> = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|pair| f32::from(i16::from_le_bytes(*pair)) / 32_768.0_f32)
                    .collect();
                let audio_seconds = samples.len() as f64 / 16_000.0;
                let ticket = tracker.begin(audio_seconds.max(1e-6), 0.0);
                let outcome = session.accept_pcm(&samples, 16_000);
                let report = tracker.finish(
                    ticket,
                    "transcribe",
                    "parakeet-tdt",
                    None,
                    Some(audio_seconds),
                    None,
                    if outcome.is_ok() {
                        MeasurementOutcome::Succeeded
                    } else {
                        MeasurementOutcome::Failed
                    },
                    outcome.as_ref().err().map(|_| "model_error"),
                );
                if usage_stream {
                    merge_report(&mut accumulator, report);
                }
                match outcome {
                    Ok(events) => {
                        if !send_events(&mut socket, events, language.as_deref()).await {
                            return;
                        }
                        if usage_stream && last_flush.elapsed().as_secs_f64() >= interval {
                            let since = since_flush.elapsed().as_secs_f64();
                            if let Some(usage) =
                                flush_usage(&mut accumulator, &mut sequence, since, false)
                                && send_json(&mut socket, usage).await.is_err()
                            {
                                return;
                            }
                            last_flush = std::time::Instant::now();
                            since_flush = std::time::Instant::now();
                        }
                        if send_json(&mut socket, json!({"type": "ack"}))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Err(error) => {
                        if usage_stream {
                            let since = since_flush.elapsed().as_secs_f64();
                            if let Some(usage) =
                                flush_usage(&mut accumulator, &mut sequence, since, true)
                            {
                                let _ = send_json(&mut socket, usage).await;
                            }
                        }
                        let _ = send_json(&mut socket, json!({"type": "error", "message": error}))
                            .await;
                        return;
                    }
                }
            }
            Ok(Message::Text(text)) => {
                let is_finish = serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|value| value.get("type").and_then(Value::as_str).map(str::to_owned))
                    .is_some_and(|kind| kind == "finish");
                if is_finish {
                    let ticket = tracker.begin(0.0, 0.0);
                    let outcome = session.finish();
                    let report = tracker.finish(
                        ticket,
                        "transcribe",
                        "parakeet-tdt",
                        None,
                        None,
                        None,
                        if outcome.is_ok() {
                            MeasurementOutcome::Succeeded
                        } else {
                            MeasurementOutcome::Failed
                        },
                        outcome.as_ref().err().map(|_| "model_error"),
                    );
                    if usage_stream {
                        merge_report(&mut accumulator, report);
                    }
                    match outcome {
                        Ok(events) => {
                            let _ = send_events(&mut socket, events, language.as_deref()).await;
                            if usage_stream {
                                let since = since_flush.elapsed().as_secs_f64();
                                if let Some(usage) =
                                    flush_usage(&mut accumulator, &mut sequence, since, true)
                                {
                                    let _ = send_json(&mut socket, usage).await;
                                }
                            }
                            let _ = send_json(&mut socket, json!({"type": "ack"})).await;
                        }
                        Err(error) => {
                            let _ =
                                send_json(&mut socket, json!({"type": "error", "message": error}))
                                    .await;
                        }
                    }
                    let _ = socket.close().await;
                    return;
                }
            }
            Ok(Message::Ping(payload)) => {
                let _ = socket.send(Message::Pong(payload)).await;
            }
            Ok(Message::Close(_)) | Err(_) => break,
            _ => {}
        }
    }
    if usage_stream {
        let since = since_flush.elapsed().as_secs_f64();
        if let Some(usage) = flush_usage(&mut accumulator, &mut sequence, since, true) {
            let _ = send_json(&mut socket, usage).await;
        }
    }
}

async fn send_events(
    socket: &mut WebSocket,
    events: Vec<StreamEvent>,
    language: Option<&str>,
) -> bool {
    for event in events {
        let event = match event {
            StreamEvent::Final {
                text,
                language: None,
            } if language.is_some() => StreamEvent::Final {
                text,
                language: language.map(str::to_owned),
            },
            other => other,
        };
        let value = serde_json::to_value(&event).unwrap_or(Value::Null);
        if send_json(socket, value).await.is_err() {
            return false;
        }
    }
    true
}

async fn send_json(socket: &mut WebSocket, value: Value) -> Result<(), axum::Error> {
    socket.send(Message::Text(value.to_string().into())).await
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use axum::http::HeaderValue;
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::Message as ClientMessage;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    use super::*;

    struct FakeEngine;

    struct FakeSession {
        calls: usize,
    }

    impl StreamEngine for FakeEngine {
        fn create_stream(&self) -> Result<Box<dyn StreamSession>, String> {
            Ok(Box::new(FakeSession { calls: 0 }))
        }
    }

    impl StreamSession for FakeSession {
        fn accept_pcm(
            &mut self,
            samples: &[f32],
            sample_rate: i32,
        ) -> Result<Vec<StreamEvent>, String> {
            self.calls += 1;
            Ok(vec![StreamEvent::Partial {
                text: format!("pcm {}:{}:{sample_rate}", self.calls, samples.len()),
            }])
        }

        fn finish(&mut self) -> Result<Vec<StreamEvent>, String> {
            Ok(vec![
                StreamEvent::Final {
                    text: "final".into(),
                    language: None,
                },
                StreamEvent::TurnEnd,
            ])
        }
    }

    async fn spawn_stream(token: Option<&str>) -> (String, tokio::task::JoinHandle<()>) {
        let app = router(Some(Arc::new(FakeEngine)), token.map(str::to_owned));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("ws://{address}/stream"), server)
    }

    async fn next_json(
        socket: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    ) -> Value {
        let message = tokio::time::timeout(Duration::from_secs(2), socket.next())
            .await
            .expect("message timeout")
            .expect("socket closed")
            .expect("socket error");
        match message {
            ClientMessage::Text(text) => serde_json::from_str(&text).unwrap(),
            other => panic!("unexpected message: {other:?}"),
        }
    }

    #[tokio::test]
    async fn stream_requires_bearer_token_when_configured() {
        let (url, server) = spawn_stream(Some("secret")).await;
        let request = url.into_client_request().unwrap();
        let error = connect_async(request)
            .await
            .expect_err("handshake rejected");
        match error {
            tokio_tungstenite::tungstenite::Error::Http(response) => {
                assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            }
            other => panic!("unexpected handshake error: {other:?}"),
        }
        server.abort();
    }

    #[tokio::test]
    async fn stream_emits_events_before_ack_and_flushes_on_finish() {
        let (url, server) = spawn_stream(Some("secret")).await;
        let mut request = url.into_client_request().unwrap();
        request
            .headers_mut()
            .insert("authorization", HeaderValue::from_static("Bearer secret"));
        request
            .headers_mut()
            .insert("x-language", HeaderValue::from_static("en"));
        let (mut socket, _) = connect_async(request).await.unwrap();

        socket
            .send(ClientMessage::Binary(vec![0_u8, 0, 0, 60].into()))
            .await
            .unwrap();
        let partial = next_json(&mut socket).await;
        assert_eq!(partial, json!({"type": "partial", "text": "pcm 1:2:16000"}));
        let ack = next_json(&mut socket).await;
        assert_eq!(ack, json!({"type": "ack"}));

        socket
            .send(ClientMessage::Text(r#"{"type":"finish"}"#.into()))
            .await
            .unwrap();
        assert_eq!(
            next_json(&mut socket).await,
            json!({"type": "final", "text": "final", "language": "en"})
        );
        assert_eq!(next_json(&mut socket).await, json!({"type": "turn_end"}));
        assert_eq!(next_json(&mut socket).await, json!({"type": "ack"}));
        let closed = tokio::time::timeout(Duration::from_secs(2), socket.next())
            .await
            .expect("close timeout");
        assert!(matches!(closed, None | Some(Ok(ClientMessage::Close(_)))));
        server.abort();
    }

    #[tokio::test]
    async fn stream_reports_usage_when_requested() {
        let (url, server) = spawn_stream(None).await;
        let mut request = url.into_client_request().unwrap();
        request
            .headers_mut()
            .insert("x-sap-usage-stream", HeaderValue::from_static("1"));
        let (mut socket, _) = connect_async(request).await.unwrap();
        socket
            .send(ClientMessage::Binary(vec![0_u8, 0, 0, 60].into()))
            .await
            .unwrap();
        loop {
            let event = next_json(&mut socket).await;
            if event["type"] == "ack" {
                break;
            }
        }
        socket
            .send(ClientMessage::Text(r#"{"type":"finish"}"#.into()))
            .await
            .unwrap();
        let mut saw_final_usage = false;
        loop {
            match tokio::time::timeout(Duration::from_secs(2), socket.next()).await {
                Ok(Some(Ok(ClientMessage::Text(text)))) => {
                    let event: Value = serde_json::from_str(&text).unwrap();
                    if event["type"] == "usage" {
                        assert_eq!(event["usage"]["contract_version"], 1);
                        assert_eq!(event["usage"]["streaming"]["final_report"], true);
                        saw_final_usage = true;
                    }
                }
                Ok(Some(Ok(ClientMessage::Close(_)))) | Ok(None) => break,
                Ok(Some(Err(error))) => panic!("socket error: {error}"),
                _ => break,
            }
        }
        assert!(saw_final_usage, "final usage event was not sent");
        server.abort();
    }
}
