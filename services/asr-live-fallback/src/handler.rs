//! WebSocket streaming ASR handler for `asr-live-fallback`.
//!
//! Provides a [`LiveEngine`] abstraction over sherpa-onnx [`OnlineRecognizer`]
//! plus an Axum WebSocket handler that consumes [`ChunkFrame`] audio from
//! `sap-live-core` and emits [`LiveEvent`] JSON messages.

use std::sync::Arc;

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use sap_live_core::chunk::{ChunkFrame, parse_frame};
use tracing::Instrument;

pub mod engine;
pub mod event;
pub mod stream;

pub use engine::{LiveEngine, MockLiveEngine, SherpaLiveEngine};
pub use event::LiveTextEvent;
pub use stream::LiveStream;

/// Application state shared across handlers.
#[derive(Clone)]
pub struct AppState {
    /// The live recognition engine.
    pub engine: Arc<dyn LiveEngine>,
}

/// Health check handler.
pub async fn health() -> (StatusCode, &'static str) {
    (StatusCode::OK, "ok")
}

/// WebSocket streaming handler.
///
/// Upgrades the connection, creates a fresh recognition stream, then reads
/// binary [`ChunkFrame`] messages. Audio payloads are decoded and fed to the
/// engine; resulting events are serialized as JSON text messages. An
/// end-of-stream frame triggers a final decode and a graceful close handshake.
pub async fn ws_stream(State(state): State<AppState>, ws: WebSocketUpgrade) -> impl IntoResponse {
    ws.on_upgrade(move |mut socket| async move {
        let mut stream = match state.engine.create_stream() {
            Ok(s) => s,
            Err(err) => {
                tracing::error!(%err, "failed to create recognition stream");
                let _ = socket.close().await;
                return;
            }
        };

        let run_id = stream.run_id().to_string();
        let ctx = sap_otel::UsageContext::default();
        let span = sap_otel::span("asr_live_fallback.stream", &run_id, &ctx);

        async move {
            let mut buf = Vec::new();
            while let Some(msg) = socket.recv().await {
                match msg {
                    Ok(Message::Binary(data)) => {
                        buf.extend_from_slice(&data);
                        let frames = drain_frames(&mut buf);
                        for frame in frames {
                            if frame.is_audio() {
                                let samples = pcm_i16_to_f32(&frame.payload);
                                match state.engine.decode_chunk(&mut *stream, &samples, 16_000) {
                                    Ok(events) => {
                                        if send_events(&mut socket, events).await.is_err() {
                                            return;
                                        }
                                    }
                                    Err(err) => {
                                        tracing::error!(%err, "decode chunk failed");
                                    }
                                }
                            }
                            if frame.is_end_of_stream() {
                                match state.engine.end_stream(&mut *stream) {
                                    Ok(events) => {
                                        let _ = send_events(&mut socket, events).await;
                                    }
                                    Err(err) => {
                                        tracing::error!(%err, "end stream failed");
                                    }
                                }
                                let _ = socket.close().await;
                                return;
                            }
                        }
                    }
                    Ok(Message::Close(_)) => break,
                    Ok(Message::Ping(payload)) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Ok(Message::Pong(_) | Message::Text(_)) => {}
                    Err(err) => {
                        tracing::error!(%err, "websocket receive error");
                        break;
                    }
                }
            }
            let _ = socket.close().await;
        }
        .instrument(span)
        .await;
    })
}

/// Send a batch of [`LiveTextEvent`]s over the WebSocket as JSON text messages.
async fn send_events(
    socket: &mut WebSocket,
    events: Vec<LiveTextEvent>,
) -> Result<(), axum::Error> {
    for event in events {
        let json = serde_json::to_string(&event.into_live_event()).map_err(axum::Error::new)?;
        socket.send(Message::Text(json)).await?;
    }
    Ok(())
}

/// Parse all complete [`ChunkFrame`]s from `buf`, leaving incomplete bytes in
/// place for the next call.
fn drain_frames(buf: &mut Vec<u8>) -> Vec<ChunkFrame> {
    let mut frames = Vec::new();
    while let Ok((frame, consumed)) = parse_frame(buf) {
        frames.push(frame);
        buf.drain(..consumed);
    }
    frames
}

/// Convert little-endian 16-bit PCM bytes to normalized f32 samples.
fn pcm_i16_to_f32(payload: &[u8]) -> Vec<f32> {
    payload
        .chunks_exact(2)
        .map(|chunk| f32::from(i16::from_le_bytes([chunk[0], chunk[1]])) / 32_768.0_f32)
        .collect()
}

#[cfg(test)]
#[allow(clippy::wildcard_imports)]
mod tests {
    use super::*;
    use axum::routing::get;
    use futures_util::{SinkExt, StreamExt};
    use sap_live_core::chunk::{FLAG_AUDIO_CHUNK, FLAG_END_OF_STREAM};

    fn make_frame(seq: u32, payload: &[u8], flags: u8) -> Vec<u8> {
        let mut data = Vec::with_capacity(9 + payload.len());
        data.extend_from_slice(&seq.to_be_bytes());
        data.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        data.push(flags);
        data.extend_from_slice(payload);
        data
    }

    #[tokio::test]
    async fn health_returns_ok() {
        let (status, body) = health().await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "ok");
    }

    #[test]
    fn drain_frames_parses_complete_frames() {
        let payload = vec![0x01_u8, 0x00, 0x02, 0x00]; // two i16 samples
        let frame1 = make_frame(0, &payload, FLAG_AUDIO_CHUNK);
        let frame2 = make_frame(1, b"done", FLAG_END_OF_STREAM);
        let mut buf = Vec::new();
        buf.extend_from_slice(&frame1);
        buf.extend_from_slice(&frame2);
        let frames = drain_frames(&mut buf);
        assert_eq!(frames.len(), 2);
        assert!(frames[0].is_audio());
        assert!(frames[1].is_end_of_stream());
        assert!(buf.is_empty());
    }

    #[test]
    fn drain_frames_keeps_incomplete_data() {
        let mut buf = make_frame(0, b"hello", FLAG_AUDIO_CHUNK);
        buf.truncate(5); // too short for a header
        let frames = drain_frames(&mut buf);
        assert!(frames.is_empty());
        assert_eq!(buf.len(), 5);
    }

    #[test]
    fn pcm_i16_to_f32_converts() {
        let bytes = [0x00_u8, 0x00, 0xFF, 0x7F]; // 0, 32767
        let samples = pcm_i16_to_f32(&bytes);
        assert_eq!(samples.len(), 2);
        assert!((samples[0]).abs() < f32::EPSILON);
        assert!((samples[1] - 0.999_969_5).abs() < f32::EPSILON);
    }

    #[tokio::test]
    async fn ws_stream_with_mock_engine() {
        let state = AppState {
            engine: Arc::new(MockLiveEngine),
        };
        let app = axum::Router::new()
            .route("/stream", get(ws_stream))
            .with_state(state);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let url = format!("ws://{}/stream", addr);
        let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();

        let frame = make_frame(0, &[0x01_u8, 0x00], FLAG_AUDIO_CHUNK);
        ws.send(tokio_tungstenite::tungstenite::Message::Binary(frame))
            .await
            .unwrap();

        let msg = ws.next().await.unwrap().unwrap();
        let text = msg.to_text().unwrap();
        assert!(text.contains("partial_text"));

        let eos = make_frame(1, b"", FLAG_END_OF_STREAM);
        ws.send(tokio_tungstenite::tungstenite::Message::Binary(eos))
            .await
            .unwrap();

        let mut saw_final = false;
        while let Some(msg) = ws.next().await {
            let msg = msg.unwrap();
            if let tokio_tungstenite::tungstenite::Message::Text(text) = msg {
                if text.contains("final_text") {
                    saw_final = true;
                }
            } else if msg.is_close() {
                break;
            }
        }
        assert!(saw_final);
    }
}
