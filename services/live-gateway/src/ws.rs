//! WebSocket upgrade handler with query-param token auth and chunk ingestion.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use tokio::sync::mpsc;
use uuid::Uuid;

use sap_auth::middleware::extract_token_from_query;
use sap_live_core::chunk::{ChunkFrame, parse_frame};
use sap_live_core::events::LiveEvent;

use crate::AppState;
use crate::auth::{WsAuthError, validate_ws_token};
use crate::session::SessionId;

/// `GET /v1/live-sessions/{session_id}/stream` — WebSocket upgrade handler.
///
/// Validates the `access_token` query parameter before upgrading; rejects with
/// 401 (bad/missing token) or 404 (unknown session) so no upgrade happens.
pub async fn ws_stream_handler(
    ws: WebSocketUpgrade,
    Path(session_id): Path<Uuid>,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    let query_str = params
        .get("access_token")
        .map(|t| format!("access_token={t}"));

    let token_str = match query_str.as_deref().and_then(extract_token_from_query) {
        Some(token) => token.0,
        None => {
            return (
                StatusCode::UNAUTHORIZED,
                "access_token query parameter missing",
            )
                .into_response();
        }
    };

    let validated_sid = match validate_ws_token(&token_str, &state.sessions).await {
        Ok(sid) => sid,
        Err(WsAuthError::InvalidToken | WsAuthError::MissingToken) => {
            return (StatusCode::UNAUTHORIZED, "access_token invalid or expired").into_response();
        }
        Err(WsAuthError::SessionNotFound) => {
            return (StatusCode::NOT_FOUND, "session not found for token").into_response();
        }
    };

    let path_sid = SessionId::from(session_id);

    ws.on_upgrade(move |socket| handle_ws_connection(socket, path_sid, validated_sid, state))
}

/// Run a single WebSocket connection to completion, then clean up.
async fn handle_ws_connection(
    mut socket: WebSocket,
    path_sid: SessionId,
    validated_sid: SessionId,
    state: Arc<AppState>,
) {
    if path_sid != validated_sid {
        tracing::warn!(
            ?path_sid,
            ?validated_sid,
            "session id mismatch between path and token"
        );
        let _ = socket.close().await;
        return;
    }

    let (tx, mut rx) = mpsc::unbounded_channel::<LiveEvent>();

    {
        let mut connections = state.connections.write().await;
        connections.entry(validated_sid).or_default().push(tx);
    }

    // Initial ack on connect.
    let initial = LiveEvent::Ack { watermark: 0 };
    match serde_json::to_string(&initial) {
        Ok(json) => {
            let _ = socket.send(Message::Text(json)).await;
        }
        Err(e) => {
            tracing::warn!(%e, "failed to serialize initial ack");
        }
    }

    let mut buf = Vec::new();
    loop {
        tokio::select! {
            event = rx.recv() => {
                let Some(event) = event else { break };
                let Ok(json) = serde_json::to_string(&event) else { continue };
                if socket.send(Message::Text(json)).await.is_err() {
                    break;
                }
            }
            msg = socket.recv() => {
                match msg {
                    Some(Ok(Message::Binary(data))) => {
                        buf.extend_from_slice(&data);
                        let frames = drain_frames(&mut buf);
                        for frame in frames {
                            state.chunk_handler.handle_chunk(validated_sid, frame).await;
                        }
                    }
                    Some(Ok(Message::Close(_))) => break,
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_) | Message::Text(_))) => {}
                    Some(Err(e)) => {
                        tracing::debug!(%e, "websocket receive error");
                        break;
                    }
                    None => break,
                }
            }
        }
    }

    // Drop the receive half so our sender reports `is_closed()`.
    drop(rx);

    let remaining = {
        let mut connections = state.connections.write().await;
        let count = match connections.get_mut(&validated_sid) {
            Some(vec) => {
                vec.retain(|sender| !sender.is_closed());
                vec.len()
            }
            None => 0,
        };
        if count == 0 {
            connections.remove(&validated_sid);
        }
        count
    };

    if remaining == 0 {
        state.recorder.finalize_recording(validated_sid).await;
        match state.state_machine.close_session(validated_sid).await {
            Ok(crate::state_machine::CloseOutcome::AwaitingHandoff) => {
                let mut conn = state.redis.clone();
                let shared_volume = std::path::Path::new(&state.config.shared_volume_root);
                if let Err(e) =
                    crate::handoff::auto_fire_on_close(validated_sid, &mut conn, shared_volume)
                        .await
                {
                    tracing::error!(%validated_sid, %e, "failed to auto-fire handoff on close");
                }
            }
            Ok(_) => {}
            Err(e) => {
                tracing::error!(%validated_sid, %e, "failed to close session");
            }
        }
        state.turn_pipeline.end_session(validated_sid).await;
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use sap_live_core::chunk::{FLAG_AUDIO_CHUNK, FLAG_END_OF_STREAM};

    fn make_frame(seq: u32, payload: &[u8], flags: u8) -> Vec<u8> {
        let mut data = Vec::with_capacity(9 + payload.len());
        data.extend_from_slice(&seq.to_be_bytes());
        data.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        data.push(flags);
        data.extend_from_slice(payload);
        data
    }

    #[test]
    fn drain_frames_parses_complete_frames() {
        let frame1 = make_frame(0, b"hello", FLAG_AUDIO_CHUNK);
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
        buf.truncate(5);
        let frames = drain_frames(&mut buf);
        assert!(frames.is_empty());
        assert_eq!(buf.len(), 5);
    }
}
