use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use sap_domain::{DraftAnnotation, DraftMode, SessionId, Transcript, TranscriptStatus};
use sap_processing::{
    AudioInput, StreamingAudioDecoder, TranscribePolicy, audio_duration_ms, decode_pcm16k,
    pcm16k_to_wav,
};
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
    let transcripts = state.store.get_session_transcripts(id).await?;
    let provisional = state.store.get_session_provisional_transcript(id).await?;
    let transcript = transcripts.first().map(|entry| entry.transcript.clone());
    Ok(Json(json!({
        "session_id": id,
        "status": record.status,
        "final_job_id": record.final_job_id,
        "transcript": transcript,
        "transcripts": transcripts.into_iter().map(|entry| json!({
            "stream_id": entry.stream_id,
            "channel_index": entry.channel_index,
            "transcript": entry.transcript,
        })).collect::<Vec<_>>(),
        "provisional": provisional,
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
    let Some(record) = state.store.get_session(session_id).await.ok().flatten() else {
        return;
    };
    let server_live = record.draft_mode == DraftMode::Server && state.live_transcriber.is_some();
    let mut live = if server_live {
        LiveSession::new(&state, record.clone()).await.ok()
    } else {
        None
    };
    let mut last_live: Option<Instant> = None;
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
                } else {
                    if let Some(ack) = chunk_ack(&bytes) {
                        let _ = send(&mut socket, ack).await;
                    }
                    if let Some(live) = &mut live {
                        live.push(&bytes[12..]).await;
                        let due = last_live
                            .is_none_or(|instant| instant.elapsed() >= Duration::from_millis(500));
                        if due {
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
                    }
                }
            }
            Message::Text(text) => match serde_json::from_str::<ClientMessage>(&text) {
                Ok(ClientMessage::Draft { draft }) => {
                    let validation = validate_draft(&state, &record, &draft).await;
                    let result = match validation {
                        Ok(()) => state
                            .store
                            .add_draft(session_id, &draft)
                            .await
                            .map_err(|error| error.to_string()),
                        Err(error) => Err(error),
                    };
                    match result {
                        Ok(()) => {
                            let _ = send(&mut socket, json!({"type": "draft_ack"})).await;
                        }
                        Err(error) => {
                            let _ =
                                send(&mut socket, json!({"type": "error", "message": error})).await;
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

pub(crate) async fn send(socket: &mut WebSocket, value: Value) -> Result<(), axum::Error> {
    socket.send(Message::Text(value.to_string())).await
}

pub(crate) struct LiveSession {
    record: sap_store::SessionRecord,
    spool_path: std::path::PathBuf,
    spool: Option<tokio::fs::File>,
    decoder: Option<StreamingAudioDecoder>,
    pending_pcm: Vec<i16>,
    processed_ms: u64,
    transcript: Transcript,
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.spool_path);
    }
}

impl LiveSession {
    pub(crate) async fn new(
        state: &AppState,
        record: sap_store::SessionRecord,
    ) -> Result<Self, String> {
        let spool_path = std::env::temp_dir().join(format!(
            "sap-live-{}-{}.audio",
            record.id,
            uuid::Uuid::new_v4()
        ));
        let mut spool = tokio::fs::File::create(&spool_path)
            .await
            .map_err(|error| error.to_string())?;
        let mut decoder = StreamingAudioDecoder::new().ok();
        let mut transcript = state
            .store
            .get_session_provisional_transcript(record.id)
            .await
            .ok()
            .flatten()
            .unwrap_or(Transcript {
                status: TranscriptStatus::Provisional,
                language: None,
                utterances: Vec::new(),
            });
        let processed_ms = transcript
            .utterances
            .last()
            .map_or(0, |utterance| utterance.end_ms);
        let chunks = state
            .store
            .list_session_chunks(record.id)
            .await
            .unwrap_or_default();
        if let Some(audio_store) = state.audio_stores.get(&record.destination) {
            for chunk in chunks {
                let Ok(mut reader) = audio_store.get(&chunk.object_key).await else {
                    continue;
                };
                let mut buffer = vec![0_u8; 64 * 1024];
                loop {
                    let read = match tokio::io::AsyncReadExt::read(&mut reader, &mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(read) => read,
                    };
                    let bytes = &buffer[..read];
                    tokio::io::AsyncWriteExt::write_all(&mut spool, bytes)
                        .await
                        .map_err(|error| error.to_string())?;
                    let mut failed = false;
                    if let Some(decoder) = &mut decoder
                        && decoder.push(bytes).await.is_err()
                    {
                        failed = true;
                    }
                    if failed {
                        decoder = None;
                    }
                }
            }
        }
        let mut pending_pcm = Vec::new();
        if let Some(decoder) = &mut decoder {
            let drained = decoder.drain(Duration::from_millis(300)).await;
            let skip = usize::try_from(processed_ms.min(1_000_000) * 16).unwrap_or(0);
            if skip < drained.len() {
                pending_pcm.extend_from_slice(&drained[skip..]);
            }
        }
        transcript.status = TranscriptStatus::Provisional;
        Ok(Self {
            record,
            spool_path,
            spool: Some(spool),
            decoder,
            pending_pcm,
            processed_ms,
            transcript,
        })
    }

    pub(crate) async fn push(&mut self, bytes: &[u8]) {
        if let Some(spool) = &mut self.spool
            && tokio::io::AsyncWriteExt::write_all(spool, bytes)
                .await
                .is_err()
        {
            self.spool = None;
        }
        if let Some(decoder) = &mut self.decoder
            && decoder.push(bytes).await.is_err()
        {
            self.decoder = None;
        }
    }

    pub(crate) async fn publish(
        &mut self,
        state: &AppState,
    ) -> Result<Option<(Transcript, Vec<i16>)>, String> {
        let Some(transcriber) = state.live_transcriber.as_ref() else {
            return Ok(None);
        };
        if let Some(decoder) = &mut self.decoder {
            self.pending_pcm
                .extend(decoder.drain(Duration::from_millis(300)).await);
        } else {
            if let Some(spool) = &mut self.spool {
                let _ = tokio::io::AsyncWriteExt::flush(spool).await;
            }
            let bytes = tokio::fs::read(&self.spool_path)
                .await
                .map_err(|error| error.to_string())?;
            let pcm = decode_pcm16k(&bytes, &self.record.media_type)
                .await
                .map_err(|error| error.to_string())?;
            let skip = usize::try_from(self.processed_ms * 16).unwrap_or(usize::MAX);
            if skip < pcm.len() {
                self.pending_pcm.extend_from_slice(&pcm[skip..]);
            }
        }
        if self.pending_pcm.is_empty() {
            if let Some(spool) = &mut self.spool {
                let _ = tokio::io::AsyncWriteExt::flush(spool).await;
            }
            let bytes = tokio::fs::read(&self.spool_path)
                .await
                .map_err(|error| error.to_string())?;
            if !bytes.is_empty() {
                let pcm = decode_pcm16k(&bytes, &self.record.media_type)
                    .await
                    .map_err(|error| error.to_string())?;
                let skip = usize::try_from(self.processed_ms * 16).unwrap_or(usize::MAX);
                if skip < pcm.len() {
                    self.pending_pcm.extend_from_slice(&pcm[skip..]);
                }
            }
        }
        if self.pending_pcm.len() < 8_000 {
            return Ok(None);
        }
        let new_pcm = std::mem::take(&mut self.pending_pcm);
        let wav = pcm16k_to_wav(&new_pcm).map_err(|error| error.to_string())?;
        let policy: TranscribePolicy =
            serde_json::from_value(self.record.policy.clone()).unwrap_or_default();
        let window = transcriber
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &policy,
            )
            .await
            .map_err(|error| error.to_string())?;
        for mut utterance in window.utterances {
            utterance.start_ms += self.processed_ms;
            utterance.end_ms += self.processed_ms;
            for word in &mut utterance.words {
                word.start_ms += self.processed_ms;
                word.end_ms += self.processed_ms;
            }
            self.transcript.utterances.push(utterance);
        }
        if self.transcript.language.is_none() {
            self.transcript.language = window.language;
        }
        self.transcript.status = TranscriptStatus::Provisional;
        self.processed_ms += u64::try_from(new_pcm.len() * 1000 / 16_000).unwrap_or(0);
        state
            .store
            .publish_provisional_transcript(self.record.id, &self.transcript)
            .await
            .map_err(|error| error.to_string())?;
        Ok(Some((self.transcript.clone(), new_pcm)))
    }
}

async fn validate_draft(
    state: &AppState,
    record: &sap_store::SessionRecord,
    draft: &DraftAnnotation,
) -> Result<(), String> {
    let chunks = state
        .store
        .list_session_chunks(record.id)
        .await
        .map_err(|error| error.to_string())?;
    let matching: Vec<_> = chunks
        .into_iter()
        .filter(|chunk| {
            chunk.stream_id == draft.stream_id && chunk.channel_index == draft.channel_index
        })
        .collect();
    if matching.is_empty() {
        return Err("draft references audio with no committed chunks".into());
    }
    let store = state
        .audio_stores
        .get(&record.destination)
        .ok_or_else(|| "destination unavailable".to_owned())?;
    let mut audio = Vec::new();
    for chunk in matching {
        let mut reader = store
            .get(&chunk.object_key)
            .await
            .map_err(|error| error.to_string())?;
        tokio::io::AsyncReadExt::read_to_end(&mut reader, &mut audio)
            .await
            .map_err(|error| error.to_string())?;
    }
    let duration = audio_duration_ms(&audio, &record.media_type)
        .await
        .map_err(|error| error.to_string())?;
    if draft.end_ms > duration {
        return Err(format!(
            "draft ends at {} ms but committed audio is {duration} ms",
            draft.end_ms
        ));
    }
    Ok(())
}

pub(crate) fn chunk_ack(bytes: &[u8]) -> Option<Value> {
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
pub(crate) async fn handle_chunk(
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
