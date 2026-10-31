//! WebSocket upgrade handler with query-param token auth and chunk ingestion.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use chrono::{DateTime, Utc};
use tokio::sync::mpsc;
use uuid::Uuid;

use sap_auth::config::AuthConfig;
use sap_auth::error::AuthError;
use sap_auth::token::access_token_expires_at;
use sap_auth::ws_auth::validate_ws_token as validate_ws_token_hmac;
use sap_live_core::chunk::{ChunkFrame, parse_frame};
use sap_live_core::events::LiveEvent;

use crate::AppState;
use crate::auth::{WsAuthError, validate_ws_token};
use crate::session::SessionId;

/// Warn a client this many seconds before its access token expires.
const TOKEN_EXPIRY_WARNING_SECS: i64 = 300;
/// Minimum interval between in-band `auth_refresh` attempts per connection.
const REFRESH_RATE_LIMIT: Duration = Duration::from_secs(30);

/// `GET /v1/live-sessions/{session_id}/stream` — WebSocket upgrade handler.
///
/// Validates the `access_token` query parameter (HMAC + session_id cross-check)
/// before upgrading; rejects with 401 (bad/missing/mismatched token) or 404
/// (unknown session) so no upgrade happens.
pub async fn ws_stream_handler(
    ws: WebSocketUpgrade,
    Path(session_id): Path<Uuid>,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    let path_sid = SessionId::from(session_id);

    let token_str = match params.get("access_token") {
        Some(token) if !token.is_empty() => token.clone(),
        _ => {
            return unauthorized("missing_token").into_response();
        }
    };

    let validated_sid =
        match validate_ws_token(&token_str, &path_sid, &state.auth_config, &state.sessions).await {
            Ok(sid) => sid,
            Err(WsAuthError::SessionIdMismatch) => {
                return unauthorized("session_id_mismatch").into_response();
            }
            Err(WsAuthError::SessionNotFound) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(serde_json::json!({ "error": "session_not_found" })),
                )
                    .into_response();
            }
            Err(WsAuthError::MissingToken | WsAuthError::InvalidToken) => {
                return unauthorized("invalid_token").into_response();
            }
        };

    let expires_at = access_token_expires_at(&token_str, &state.auth_config).ok();

    ws.on_upgrade(move |socket| {
        handle_ws_connection(socket, path_sid, validated_sid, state, expires_at)
    })
}

/// Run a single WebSocket connection to completion, then clean up.
async fn handle_ws_connection(
    mut socket: WebSocket,
    path_sid: SessionId,
    validated_sid: SessionId,
    state: Arc<AppState>,
    expires_at: Option<DateTime<Utc>>,
) {
    // The upgrade handler already guarantees these match.
    debug_assert_eq!(path_sid, validated_sid);

    let stream_id = assign_stream_id(&state, validated_sid).await;
    let (tx, mut rx) = mpsc::unbounded_channel::<LiveEvent>();

    {
        let mut connections = state.connections.write().await;
        connections
            .entry(validated_sid)
            .or_default()
            .insert(stream_id.clone(), tx);
    }

    // Connection-scoped ack on accept, carrying the server-assigned stream id.
    let initial = LiveEvent::StreamAck {
        stream_id: stream_id.clone(),
        watermark: 0,
    };
    match serde_json::to_string(&initial) {
        Ok(json) => {
            let _ = socket.send(Message::Text(json)).await;
        }
        Err(e) => {
            tracing::warn!(%e, "failed to serialize initial stream_ack");
        }
    }

    let hint_delay = expiry_hint_delay(expires_at);
    let mut hint_sent = false;
    let mut last_refresh: Option<Instant> = None;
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
                            state
                                .chunk_handler
                                .handle_chunk(validated_sid, &stream_id, frame)
                                .await;
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        if let Some(resp) = handle_auth_refresh(
                            &text,
                            &validated_sid,
                            &state.auth_config,
                            &mut last_refresh,
                        ) && socket.send(Message::Text(resp)).await.is_err()
                        {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) => break,
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Err(e)) => {
                        tracing::debug!(%e, "websocket receive error");
                        break;
                    }
                    None => break,
                }
            }
            _ = async {
                match hint_delay {
                    Some(delay) => tokio::time::sleep(delay).await,
                    None => std::future::pending::<()>().await,
                }
            }, if !hint_sent => {
                hint_sent = true;
                let hint = serde_json::json!({
                    "type": "token_expiring",
                    "expires_in_seconds": TOKEN_EXPIRY_WARNING_SECS,
                })
                .to_string();
                if socket.send(Message::Text(hint)).await.is_err() {
                    break;
                }
            }
        }
    }

    // Drop the receive half so our sender reports `is_closed()`.
    drop(rx);

    let remaining = {
        let mut connections = state.connections.write().await;
        let count = match connections.get_mut(&validated_sid) {
            Some(streams) => {
                streams.retain(|_, sender| !sender.is_closed());
                streams.remove(&stream_id);
                streams.len()
            }
            None => 0,
        };
        if count == 0 {
            connections.remove(&validated_sid);
        }
        count
    };

    // Finalize this stream's in-flight turns regardless of session lifetime.
    state
        .turn_pipeline
        .end_stream(validated_sid, &stream_id)
        .await;

    if remaining == 0 {
        if let Err(e) = state.chunk_handler.finalize_session(validated_sid).await {
            tracing::error!(%validated_sid, %e, "failed to finalize session recording");
        }
        state.stream_counters.write().await.remove(&validated_sid);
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
        crate::usage::record_session_usage(state.as_ref(), validated_sid).await;
    }
}

/// Assign the next per-session monotonic stream id.
async fn assign_stream_id(state: &Arc<AppState>, session_id: SessionId) -> String {
    let mut counters = state.stream_counters.write().await;
    let counter = counters.entry(session_id).or_insert(0);
    let id = counter.to_string();
    *counter += 1;
    id
}

/// Handle an in-band `auth_refresh` message, returning a reply to send (or
/// `None` when the message is not an `auth_refresh` or the refresh succeeded).
///
/// A rejected refresh never disconnects the client: the previous token stays
/// active and its natural expiry governs the session lifetime.
fn handle_auth_refresh(
    text: &str,
    session_id: &SessionId,
    config: &AuthConfig,
    last_refresh: &mut Option<Instant>,
) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let obj = value.as_object()?;
    if obj.get("type")?.as_str()? != "auth_refresh" {
        return None;
    }
    let new_token = obj.get("access_token")?.as_str()?.to_string();

    if let Some(last) = *last_refresh
        && last.elapsed() < REFRESH_RATE_LIMIT
    {
        return Some(auth_refresh_error("rate_limited"));
    }
    *last_refresh = Some(Instant::now());

    match validate_ws_token_hmac(&new_token, session_id, config) {
        Ok(_) => {
            tracing::info!(%session_id, "in-band auth refresh accepted");
            None
        }
        Err(e) => {
            let reason = auth_refresh_reason(&e);
            tracing::warn!(%session_id, %reason, "in-band auth refresh rejected");
            Some(auth_refresh_error(reason))
        }
    }
}

/// Map an [`AuthError`] to a stable failure category for `auth_refresh_error`.
fn auth_refresh_reason(e: &AuthError) -> &'static str {
    match e {
        AuthError::InvalidTokenFormat => "invalid_token_format",
        AuthError::InvalidSignature => "invalid_signature",
        AuthError::TokenExpired { .. } => "token_expired",
        AuthError::SessionIdMismatch => "session_id_mismatch",
        _ => "invalid_token",
    }
}

fn auth_refresh_error(reason: &str) -> String {
    serde_json::json!({ "type": "auth_refresh_error", "reason": reason }).to_string()
}

/// Compute how long to wait before emitting the `token_expiring` hint.
fn expiry_hint_delay(expires_at: Option<DateTime<Utc>>) -> Option<Duration> {
    expires_at.map(|exp| {
        let remaining = exp.signed_duration_since(Utc::now()).num_seconds();
        let delay = remaining - TOKEN_EXPIRY_WARNING_SECS;
        if delay <= 0 {
            Duration::ZERO
        } else {
            Duration::from_secs(delay as u64)
        }
    })
}

fn unauthorized(reason: &str) -> axum::response::Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({ "error": "unauthorized", "reason": reason })),
    )
        .into_response()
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

    #[test]
    fn expiry_hint_delay_is_zero_when_already_within_window() {
        let exp = Utc::now() + chrono::Duration::seconds(100);
        assert_eq!(expiry_hint_delay(Some(exp)), Some(Duration::ZERO));
    }

    #[test]
    fn expiry_hint_delay_is_positive_when_far_out() {
        let exp = Utc::now() + chrono::Duration::seconds(1_000);
        let delay = expiry_hint_delay(Some(exp)).unwrap();
        assert!(delay > Duration::ZERO);
        assert!(delay <= Duration::from_secs(700));
    }

    #[test]
    fn expiry_hint_delay_is_none_without_expiry() {
        assert_eq!(expiry_hint_delay(None), None);
    }
}
