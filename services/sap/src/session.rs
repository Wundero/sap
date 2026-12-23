use axum::Json;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use sap_domain::{DraftAnnotation, DraftMode, SessionId};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api::{ApiError, AppState};

#[derive(Deserialize)]
pub(crate) struct CreateSession {
    destination: Option<String>,
    #[serde(default = "default_draft_mode")]
    draft_mode: DraftMode,
    #[serde(default = "default_media_type")]
    media_type: String,
    #[serde(default)]
    policy: Value,
}

fn default_draft_mode() -> DraftMode {
    DraftMode::Server
}

fn default_media_type() -> String {
    "audio/webm".into()
}

pub(crate) async fn create_session(
    State(state): State<AppState>,
    Json(request): Json<CreateSession>,
) -> Result<Json<Value>, ApiError> {
    let destination = request
        .destination
        .unwrap_or_else(|| state.audio_stores.default_name().to_owned());
    if !state.audio_stores.contains(&destination) {
        return Err(ApiError::BadRequest(format!(
            "unknown destination '{destination}'"
        )));
    }
    let policy = if request.policy.is_null() {
        json!({})
    } else {
        request.policy
    };
    let id = state
        .store
        .create_session(
            &destination,
            request.draft_mode,
            &request.media_type,
            policy,
        )
        .await?;
    Ok(Json(json!({
        "id": id,
        "stream_url": format!("/v1/sessions/{id}/stream"),
    })))
}

pub(crate) async fn get_session(
    State(state): State<AppState>,
    Path(session_id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let record = state
        .store
        .get_session(SessionId(session_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("session not found".into()))?;
    Ok(Json(json!({
        "id": record.id,
        "destination": record.destination,
        "draft_mode": record.draft_mode,
        "status": record.status,
        "final_job_id": record.final_job_id,
    })))
}

pub(crate) async fn get_transcript(
    State(state): State<AppState>,
    Path(session_id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let id = SessionId(session_id);
    let record = state
        .store
        .get_session(id)
        .await?
        .ok_or_else(|| ApiError::NotFound("session not found".into()))?;
    let transcript = state.store.get_session_transcript(id).await?;
    Ok(Json(json!({
        "session_id": id,
        "status": record.status,
        "final_job_id": record.final_job_id,
        "transcript": transcript,
    })))
}

pub(crate) async fn attach_stream(
    State(state): State<AppState>,
    Path(session_id): Path<Uuid>,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let id = SessionId(session_id);
    let record = state
        .store
        .get_session(id)
        .await?
        .ok_or_else(|| ApiError::NotFound("session not found".into()))?;
    if !state.audio_stores.contains(&record.destination) {
        return Err(ApiError::Internal(format!(
            "session destination '{}' is not configured on this server",
            record.destination
        )));
    }
    Ok(upgrade
        .on_upgrade(move |socket| handle_socket(socket, state, id))
        .into_response())
}

async fn handle_socket(mut socket: WebSocket, state: AppState, session_id: SessionId) {
    loop {
        let message = match socket.recv().await {
            Some(Ok(message)) => message,
            _ => break,
        };
        match message {
            Message::Binary(bytes) => {
                if let Err(error) = handle_chunk(&state, session_id, &bytes).await {
                    let _ = send(&mut socket, json!({"type": "error", "message": error.1})).await;
                    if error.0 {
                        break;
                    }
                } else if let Some(ack) = chunk_ack(&bytes) {
                    let _ = send(&mut socket, ack).await;
                }
            }
            Message::Text(text) => match serde_json::from_str::<ClientMessage>(&text) {
                Ok(ClientMessage::Draft { draft }) => {
                    match state.store.add_draft(session_id, &draft).await {
                        Ok(()) => {
                            let _ = send(&mut socket, json!({"type": "draft_ack"})).await;
                        }
                        Err(error) => {
                            let _ = send(
                                &mut socket,
                                json!({"type": "error", "message": error.to_string()}),
                            )
                            .await;
                        }
                    }
                }
                Ok(ClientMessage::Close) => match state.store.close_session(session_id).await {
                    Ok(_) => {
                        let _ = send(&mut socket, json!({"type": "closed"})).await;
                        break;
                    }
                    Err(error) => {
                        let _ = send(
                            &mut socket,
                            json!({"type": "error", "message": error.to_string()}),
                        )
                        .await;
                    }
                },
                Err(error) => {
                    let _ = send(
                        &mut socket,
                        json!({"type": "error", "message": format!("invalid message: {error}")}),
                    )
                    .await;
                }
            },
            Message::Close(_) => break,
            _ => {}
        }
    }
}

async fn send(socket: &mut WebSocket, value: Value) -> Result<(), axum::Error> {
    socket.send(Message::Text(value.to_string())).await
}

fn chunk_ack(bytes: &[u8]) -> Option<Value> {
    (bytes.len() >= 12).then(|| {
        json!({
            "type": "chunk_ack",
            "stream_id": u16::from_be_bytes([bytes[0], bytes[1]]),
            "channel_index": u16::from_be_bytes([bytes[2], bytes[3]]),
            "sequence_index": u64::from_be_bytes(bytes[4..12].try_into().expect("eight bytes")),
        })
    })
}

/// Returns `(fatal, message)`.
async fn handle_chunk(
    state: &AppState,
    session_id: SessionId,
    bytes: &[u8],
) -> Result<(), (bool, String)> {
    if bytes.len() < 12 {
        return Err((
            false,
            "binary chunk must start with a 12-byte header".into(),
        ));
    }
    let stream_id = u16::from_be_bytes([bytes[0], bytes[1]]);
    let channel_index = u16::from_be_bytes([bytes[2], bytes[3]]);
    let sequence_index = u64::from_be_bytes(bytes[4..12].try_into().expect("eight bytes"));
    if state
        .store
        .has_session_chunk(session_id, stream_id, channel_index, sequence_index)
        .await
        .map_err(|error| (false, error.to_string()))?
    {
        return Ok(());
    }
    let record = state
        .store
        .get_session(session_id)
        .await
        .map_err(|error| (false, error.to_string()))?
        .ok_or_else(|| (true, "session not found".to_owned()))?;
    let audio_store = state
        .audio_stores
        .get(&record.destination)
        .ok_or_else(|| (true, "destination is unavailable".to_owned()))?;
    let key =
        format!("sessions/{session_id}/chunks/{stream_id}/{channel_index}/{sequence_index:020}");
    let payload = &bytes[12..];
    let mut reader: &[u8] = payload;
    let stored = audio_store
        .put(&key, &mut reader)
        .await
        .map_err(|error| (false, error.to_string()))?;
    let size = i64::try_from(stored.size).map_err(|_| (true, "chunk is too large".to_owned()))?;
    state
        .store
        .add_session_chunk(
            session_id,
            stream_id,
            channel_index,
            sequence_index,
            &key,
            size,
        )
        .await
        .map_err(|error| (false, error.to_string()))?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClientMessage {
    Draft { draft: DraftAnnotation },
    Close,
}
