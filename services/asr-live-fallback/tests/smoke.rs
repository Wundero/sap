//! Smoke test for the `asr-live-fallback` WebSocket endpoint.
//!
//! Ignored by default because it spins up a real HTTP server. Run with
//! `cargo test -p asr-live-fallback --test smoke -- --ignored`.

use std::sync::Arc;

use asr_live_fallback::handler::{AppState, MockLiveEngine, ws_stream};
use axum::{Router, routing::get};
use futures_util::{SinkExt, StreamExt};

fn make_frame(seq: u32, payload: &[u8], flags: u8) -> Vec<u8> {
    let mut data = Vec::with_capacity(9 + payload.len());
    data.extend_from_slice(&seq.to_be_bytes());
    data.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    data.push(flags);
    data.extend_from_slice(payload);
    data
}

#[tokio::test]
#[ignore = "smoke test: spins up a real HTTP server"]
async fn smoke_ws_stream_with_mock_engine() {
    let state = AppState {
        engine: Arc::new(MockLiveEngine),
    };
    let app = Router::new()
        .route("/stream", get(ws_stream))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let url = format!("ws://{}/stream", addr);
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();

    let frame = make_frame(0, &[0x01_u8, 0x00], 0x01);
    ws.send(tokio_tungstenite::tungstenite::Message::Binary(frame))
        .await
        .unwrap();

    let msg = ws.next().await.unwrap().unwrap();
    let text = msg.to_text().unwrap();
    assert!(text.contains("partial_text"));

    let eos = make_frame(1, b"", 0x02);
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
