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

use crate::handler::require_bearer;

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
    upgrade
        .on_upgrade(move |socket| handle_socket(socket, engine, language))
        .into_response()
}

async fn handle_socket(
    mut socket: WebSocket,
    engine: Arc<dyn StreamEngine>,
    language: Option<String>,
) {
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
                match session.accept_pcm(&samples, 16_000) {
                    Ok(events) => {
                        if !send_events(&mut socket, events, language.as_deref()).await {
                            return;
                        }
                        if send_json(&mut socket, json!({"type": "ack"}))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Err(error) => {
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
                    match session.finish() {
                        Ok(events) => {
                            let _ = send_events(&mut socket, events, language.as_deref()).await;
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
