//! Upload and durable event WebSocket handling for recordings and sessions.

use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use sap_domain::{
    DraftAnnotation, DraftMode, RecordingId, RecordingSource, SessionId, SessionStatus,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::recordings::{finalize_recording, snapshot};
use crate::session::{LiveSession, send, validate_draft};
use crate::upload::{parse_chunk, store_chunk};

#[derive(Debug, Deserialize, Default)]
pub(crate) struct StreamQuery {
    #[serde(default)]
    after: Option<i64>,
}

pub(crate) async fn attach_recording_stream(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<StreamQuery>,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let Some(record) = state.store.get_recording(RecordingId(id)).await? else {
        return Err(ApiError::NotFound("recording not found".into()));
    };
    let after = query.after.unwrap_or(0);
    Ok(upgrade
        .on_upgrade(move |socket| serve_stream(socket, state, record, after))
        .into_response())
}

pub(crate) async fn attach_session_stream(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<StreamQuery>,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let session_id = SessionId(id);
    let Some(session) = state.store.get_session(session_id).await? else {
        return Err(ApiError::NotFound("session not found".into()));
    };
    let recording_id = state
        .store
        .ensure_recording(session_id, RecordingSource::Live)
        .await?;
    let Some(record) = state.store.get_recording(recording_id).await? else {
        return Err(ApiError::Internal("recording disappeared".into()));
    };
    let after = query.after.unwrap_or(0);
    let _ = session;
    Ok(upgrade
        .on_upgrade(move |socket| serve_stream(socket, state, record, after))
        .into_response())
}

pub(crate) async fn attach_events_stream(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<StreamQuery>,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let Some(record) = state.store.get_recording(RecordingId(id)).await? else {
        return Err(ApiError::NotFound("recording not found".into()));
    };
    let after = query.after.unwrap_or(0);
    Ok(upgrade
        .on_upgrade(move |socket| serve_events(socket, state, record, after))
        .into_response())
}

async fn serve_stream(
    mut socket: WebSocket,
    state: AppState,
    record: sap_store::RecordingRecord,
    after: i64,
) {
    let Some(mut session) = state
        .store
        .get_session(record.session_id)
        .await
        .ok()
        .flatten()
    else {
        let _ = send(
            &mut socket,
            json!({"type": "error", "code": "not_found", "message": "session not found"}),
        )
        .await;
        return;
    };
    let mut live =
        if record.source == RecordingSource::Live && session.draft_mode == DraftMode::Server {
            LiveSession::new(&state, session.clone()).await.ok()
        } else {
            None
        };
    let mut last_live: Option<Instant> = None;
    let mut cursor = after;
    if let Ok(events) = state
        .store
        .list_recording_events(record.id, after, 500)
        .await
    {
        for event in events {
            cursor = cursor.max(event.id);
            let _ = send(
                &mut socket,
                json!({"type": "event", "id": event.id, "event_type": event.event_type, "data": event.payload}),
            )
            .await;
        }
    }
    match snapshot(&state, &record).await {
        Ok(snapshot) => {
            if let Some(value) = snapshot["event_cursor"].as_i64() {
                cursor = cursor.max(value);
            }
            let _ = send(
                &mut socket,
                json!({"type": "snapshot", "recording": snapshot}),
            )
            .await;
        }
        Err(error) => {
            let _ = send(
                &mut socket,
                json!({"type": "error", "code": "snapshot_failed", "message": format!("{error:?}")}),
            )
            .await;
            return;
        }
    }

    let mut tick = tokio::time::interval(Duration::from_millis(300));
    loop {
        tokio::select! {
            message = socket.recv() => {
        let message = match message {
            Some(Ok(message)) => message,
            _ => break,
        };
        match message {
            Message::Binary(bytes) => {
                if session.status != SessionStatus::Open {
                    let _ = send(
                        &mut socket,
                        json!({"type": "error", "code": "closed", "message": "session is closed", "fatal": true}),
                    )
                    .await;
                    break;
                }
                let parsed = match parse_chunk(&bytes) {
                    Ok(chunk) => chunk,
                    Err(error) => {
                        let _ = send(
                            &mut socket,
                            json!({
                                "type": "error",
                                "code": error.code,
                                "message": error.message,
                                "fatal": error.fatal,
                            }),
                        )
                        .await;
                        if error.fatal {
                            break;
                        }
                        continue;
                    }
                };
                let payload_len = parsed.payload.len();
                match store_chunk(&state, session.id, &parsed).await {
                    Ok(ack) => {
                        let _ = send(&mut socket, ack).await;
                        if let Some(live) = &mut live {
                            live.push(parsed.payload).await;
                        }
                        let due = last_live
                            .is_none_or(|instant| instant.elapsed() >= Duration::from_millis(500));
                        if due && let Some(live) = &mut live {
                            match live.publish(&state).await {
                                Ok(Some((transcript, _))) => {
                                    last_live = Some(Instant::now());
                                    let _ = send(
                                        &mut socket,
                                        json!({"type": "transcript", "transcript": transcript}),
                                    )
                                    .await;
                                }
                                Ok(None) => {}
                                Err(error) => {
                                    tracing::debug!(%error, "live provisional transcription deferred");
                                }
                            }
                        }
                        let _ = payload_len;
                    }
                    Err(error) => {
                        let _ = send(
                            &mut socket,
                            json!({
                                "type": "error",
                                "code": error.code,
                                "message": error.message,
                                "fatal": error.fatal,
                            }),
                        )
                        .await;
                        if error.fatal {
                            break;
                        }
                    }
                }
            }
            Message::Text(text) => match serde_json::from_str::<ClientMessage>(&text) {
                Ok(ClientMessage::Draft { draft }) => {
                    match handle_draft(&state, &session, &draft).await {
                        Ok(applied) => {
                            if applied {
                                let _ = state
                                    .store
                                    .append_session_recording_event(
                                        session.id,
                                        "draft",
                                        &serde_json::to_value(&draft).unwrap_or(Value::Null),
                                    )
                                    .await;
                            }
                            let _ = send(
                                &mut socket,
                                json!({
                                    "type": "draft_ack",
                                    "draft_id": draft.draft_id,
                                    "revision": draft.revision,
                                    "applied": applied,
                                }),
                            )
                            .await;
                        }
                        Err(error) => {
                            let _ = send(
                                &mut socket,
                                json!({"type": "error", "code": "invalid_draft", "message": error}),
                            )
                            .await;
                        }
                    }
                }
                Ok(ClientMessage::Close { checksum_sha256 })
                | Ok(ClientMessage::Finalize { checksum_sha256 }) => {
                    match finalize_recording(&state, &record, checksum_sha256.as_deref()).await {
                        Ok(_) => {
                            let _ = send(&mut socket, json!({"type": "closed"})).await;
                            break;
                        }
                        Err(error) => {
                            let _ = send(
                                &mut socket,
                                json!({"type": "error", "code": "finalize_failed", "message": error.to_string()}),
                            )
                            .await;
                        }
                    }
                }
                Ok(ClientMessage::ServerTranscription) => {
                    if live.is_none() && session.draft_mode == DraftMode::Client {
                        live = LiveSession::new(&state, session.clone()).await.ok();
                        if live.is_some() {
                            let _ = state
                                .store
                                .append_session_recording_event(
                                    session.id,
                                    "transcription_source",
                                    &json!({"source": "server"}),
                                )
                                .await;
                        }
                    }
                    let _ = send(
                        &mut socket,
                        json!({
                            "type": "transcription_source",
                            "source": if live.is_some() { "server" } else { "unavailable" },
                        }),
                    )
                    .await;
                }
                Err(error) => {
                    let _ = send(
                        &mut socket,
                        json!({"type": "error", "code": "invalid_message", "message": format!("invalid message: {error}")}),
                    )
                    .await;
                }
            },
            Message::Close(_) => break,
            _ => {}
        }
        if let Ok(Some(updated)) = state.store.get_session(session.id).await {
            session = updated;
        }
            }
            _ = tick.tick() => {
                if matches!(state.store.get_recording(record.id).await, Ok(None)) {
                    let _ = send(&mut socket, json!({"type": "deleted"})).await;
                    break;
                }
                if let Ok(events) = state
                    .store
                    .list_recording_events(record.id, cursor, 100)
                    .await
                {
                    for event in events {
                        cursor = cursor.max(event.id);
                        if send(
                            &mut socket,
                            json!({"type": "event", "id": event.id, "event_type": event.event_type, "data": event.payload}),
                        )
                        .await
                        .is_err()
                        {
                            return;
                        }
                    }
                }
            }
        }
    }
}

async fn handle_draft(
    state: &AppState,
    session: &sap_store::SessionRecord,
    draft: &DraftAnnotation,
) -> Result<bool, String> {
    validate_draft(state, session, draft).await?;
    state
        .store
        .upsert_draft(session.id, draft)
        .await
        .map_err(|error| error.to_string())
}

async fn serve_events(
    mut socket: WebSocket,
    state: AppState,
    record: sap_store::RecordingRecord,
    after: i64,
) {
    let mut cursor = after;
    if let Ok(events) = state
        .store
        .list_recording_events(record.id, after, 500)
        .await
    {
        for event in events {
            cursor = cursor.max(event.id);
            let _ = send(
                &mut socket,
                json!({"type": "event", "id": event.id, "event_type": event.event_type, "data": event.payload}),
            )
            .await;
        }
    }
    match snapshot(&state, &record).await {
        Ok(snapshot) => {
            if let Some(value) = snapshot["event_cursor"].as_i64() {
                cursor = cursor.max(value);
            }
            let _ = send(
                &mut socket,
                json!({"type": "snapshot", "recording": snapshot}),
            )
            .await;
        }
        Err(_) => return,
    }
    let mut tick = tokio::time::interval(Duration::from_millis(300));
    loop {
        tokio::select! {
            message = socket.recv() => {
                match message {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = socket.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
            _ = tick.tick() => {
                match state.store.get_recording(record.id).await {
                    Ok(Some(_)) => {}
                    Ok(None) => {
                        let _ = send(&mut socket, json!({"type": "deleted"})).await;
                        break;
                    }
                    Err(_) => continue,
                }
                if let Ok(events) = state.store.list_recording_events(record.id, cursor, 100).await {
                    for event in events {
                        cursor = cursor.max(event.id);
                        if send(
                            &mut socket,
                            json!({"type": "event", "id": event.id, "event_type": event.event_type, "data": event.payload}),
                        )
                        .await
                        .is_err()
                        {
                            return;
                        }
                    }
                }
            }
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClientMessage {
    Draft {
        draft: DraftAnnotation,
    },
    Close {
        #[serde(default)]
        checksum_sha256: Option<String>,
    },
    Finalize {
        #[serde(default)]
        checksum_sha256: Option<String>,
    },
    ServerTranscription,
}
