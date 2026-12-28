use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use sap_domain::{
    DraftAnnotation, DraftMode, ResourceOwner, SessionId, Transcript, TranscriptStatus,
};
use sap_processing::{
    AudioInput, StreamingAudioDecoder, TranscribePolicy, Transcriber, audio_duration_ms,
    decode_pcm16k, pcm16k_to_wav,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{Action, AuthCaller};

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateSession {
    #[schema(nullable = false)]
    destination: Option<String>,
    #[serde(default = "default_draft_mode")]
    #[schema(inline)]
    draft_mode: DraftMode,
    #[serde(default = "default_media_type")]
    media_type: String,
    #[serde(default)]
    #[schema(value_type = crate::wire::PolicyInput)]
    policy: Value,
    #[serde(default)]
    #[schema(value_type = Option<crate::wire::RollingCorrectionConfig>)]
    rolling_correction: Option<Value>,
}

fn default_draft_mode() -> DraftMode {
    DraftMode::Server
}

fn default_media_type() -> String {
    "audio/webm".into()
}

#[utoipa::path(
    post,
    path = "/v1/sessions",
    operation_id = "createSession",
    tag = "sessions",
    summary = "Create a live session",
    params(crate::wire::IdempotencyKeyHeader),
    request_body = CreateSession,
    responses((status = 200, description = "Successful response", body = crate::wire::CreatedSession))
)]
pub(crate) async fn create_session(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    caller.require(Action::LiveUse)?;
    let owner = caller.owner()?;
    let key = crate::idempotency::key(&headers)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let fingerprint = crate::idempotency::fingerprint(&body);
    crate::idempotency::precheck(
        &state.store,
        owner,
        "sessions.create",
        key.as_deref(),
        &fingerprint,
    )
    .await?;
    let request: CreateSession = crate::idempotency::parse_json(&headers, &body)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let destination = request
        .destination
        .unwrap_or_else(|| state.audio_stores.default_name().to_owned());
    if !state.audio_stores.contains(&destination) {
        return Err(ApiError::BadRequest(format!(
            "unknown destination '{destination}'"
        )));
    }
    if !state
        .store
        .destination_allowed(owner.app_id, &destination)
        .await?
    {
        return Err(ApiError::Forbidden);
    }
    let mut policy = crate::rolling::normalize_policy(request.policy, request.rolling_correction)
        .map_err(ApiError::BadRequest)?;
    let requirements = crate::compliance::resolve_policy(&state, &caller, &mut policy)?;
    crate::compliance::validate_backends(&state, &requirements).await?;
    let Some(key) = key else {
        let reservation = crate::quotas::Reservation::create(
            &state,
            owner,
            None,
            "concurrent_live_sessions",
            1,
            86_400,
        )
        .await?;
        let (id, recording_id) = state
            .store
            .create_session_with_recording(
                owner,
                &destination,
                request.draft_mode,
                &request.media_type,
                policy,
            )
            .await?;
        if let Err(error) = state
            .store
            .set_session_quota_reservation(owner, id, reservation.id())
            .await
        {
            let _ = state.store.delete_recording(owner, recording_id).await;
            return Err(error.into());
        }
        let _ = reservation.disarm();
        return Ok(Json(json!({
            "id": id,
            "recording_id": recording_id,
            "stream_url": format!("/v1/recordings/{recording_id}/stream"),
            "session_stream_url": format!("/v1/sessions/{id}/stream"),
        }))
        .into_response());
    };

    let id = SessionId::new();
    let recording_id = sap_domain::RecordingId::new();
    let reservation_id = Uuid::now_v7();
    let result = state
        .store
        .idempotent(owner, "sessions.create", &key, &fingerprint, |tx| {
            let destination = destination.clone();
            Box::pin(async move {
                sap_store::reserve_quota_in_tx(
                    tx,
                    reservation_id,
                    owner,
                    None,
                    &[sap_store::QuotaRequest {
                        dimension: "concurrent_live_sessions".into(),
                        amount: 1,
                    }],
                    86_400,
                )
                .await?;
                sap_store::create_session_tx(
                    tx,
                    owner,
                    id,
                    &destination,
                    request.draft_mode,
                    &request.media_type,
                    policy,
                )
                .await?;
                sap_store::set_session_quota_reservation_tx(tx, owner, id, reservation_id).await?;
                sap_store::create_recording_tx(
                    tx,
                    owner,
                    recording_id,
                    id,
                    sap_domain::RecordingSource::Live,
                    None,
                    None,
                    None,
                )
                .await?;
                let body = serde_json::to_vec(&json!({
                    "id": id,
                    "recording_id": recording_id,
                    "stream_url": format!("/v1/recordings/{recording_id}/stream"),
                    "session_stream_url": format!("/v1/sessions/{id}/stream"),
                }))
                .map_err(|error| sap_store::StoreError::InvalidData(error.to_string()))?;
                Ok((StatusCode::OK.as_u16(), body))
            })
        })
        .await?;
    let mut response = Response::new(Body::from(result.body));
    *response.status_mut() = StatusCode::from_u16(result.status)
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    Ok(response)
}

#[utoipa::path(
    get,
    path = "/v1/sessions/{session_id}",
    operation_id = "getSession",
    tag = "sessions",
    summary = "Get a session",
    params(("session_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = crate::wire::Session))
)]
pub(crate) async fn get_session(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(session_id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    caller.require(Action::JobsRead)?;
    let owner = caller.owner()?;
    let record = state
        .store
        .get_session(owner, SessionId(session_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("session not found".into()))?;
    Ok(Json(json!({
        "id": record.id,
        "destination": record.destination,
        "draft_mode": record.draft_mode,
        "status": record.status,
        "final_job_id": record.final_job_id,
        "rolling_correction": record.policy.get("rolling_correction"),
        "policy": record.policy,
    })))
}

#[utoipa::path(
    get,
    path = "/v1/sessions/{session_id}/transcript",
    operation_id = "getSessionTranscript",
    tag = "sessions",
    summary = "Get a session transcript",
    params(("session_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = crate::wire::SessionTranscript))
)]
pub(crate) async fn get_transcript(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(session_id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    caller.require(Action::TranscriptRead)?;
    let owner = caller.owner()?;
    let id = SessionId(session_id);
    let record = state
        .store
        .get_session(owner, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("session not found".into()))?;
    let transcripts = state.store.get_session_transcripts(owner, id).await?;
    let provisional = state
        .store
        .get_session_provisional_transcript(owner, id)
        .await?;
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

#[utoipa::path(
    get,
    path = "/v1/sessions/{session_id}/stream",
    operation_id = "attachSessionStream",
    tag = "sessions",
    summary = "Attach the session WebSocket",
    params(("session_id" = Uuid, Path), crate::recording_stream::StreamQuery),
    responses((status = 101, description = "WebSocket upgrade")),
    extensions(("x-websocket" = json!(true)))
)]
pub(crate) async fn attach_stream(
    state: State<AppState>,
    AuthCaller(caller): AuthCaller,
    path: Path<Uuid>,
    query: axum::extract::Query<crate::recording_stream::StreamQuery>,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    caller.require(Action::LiveUse)?;
    let owner = caller.owner()?;
    let id = SessionId(path.0);
    let record = state
        .store
        .get_session(owner, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("session not found".into()))?;
    if !state.audio_stores.contains(&record.destination) {
        return Err(ApiError::Internal(format!(
            "session destination '{}' is not configured on this server",
            record.destination
        )));
    }
    crate::recording_stream::attach_session_stream(state, owner, path, query, upgrade).await
}

pub(crate) async fn send(socket: &mut WebSocket, value: Value) -> Result<(), axum::Error> {
    socket.send(Message::Text(value.to_string().into())).await
}

pub(crate) async fn send_reconnect(socket: &mut WebSocket) {
    if send(socket, crate::shutdown::reconnect_message())
        .await
        .is_ok()
    {
        let _ = socket.send(Message::Close(None)).await;
    }
}

pub(crate) struct LiveSession {
    owner: ResourceOwner,
    record: sap_store::SessionRecord,
    spool_path: std::path::PathBuf,
    spool: Option<tokio::fs::File>,
    decoder: Option<StreamingAudioDecoder>,
    pending_pcm: Vec<i16>,
    processed_ms: u64,
    transcript: Transcript,
    transcriber: Option<Arc<dyn Transcriber>>,
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.spool_path);
    }
}

impl LiveSession {
    pub(crate) async fn new(
        state: &AppState,
        owner: ResourceOwner,
        record: sap_store::SessionRecord,
    ) -> Result<Self, String> {
        let requirements = state.compliance.requirements_for_policy(&record.policy);
        state
            .compliance
            .check_profiles(&requirements)
            .map_err(|error| error.to_string())?;
        let transcriber = match &state.pipeline {
            Some(runtime) => Some(
                runtime
                    .pipeline_for(&requirements)
                    .await
                    .map_err(|error| format!("compliance policy: {error}"))?
                    .asr
                    .clone(),
            ),
            None => state.live_transcriber.clone(),
        };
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
            .get_session_provisional_transcript(owner, record.id)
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
            .list_session_chunks(owner, record.id)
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
        let mut decoder_failed = false;
        if let Some(decoder) = &mut decoder {
            if let Ok(drained) = decoder.drain(Duration::from_millis(300)).await {
                let skip = usize::try_from(processed_ms.min(1_000_000) * 16).unwrap_or(0);
                if skip < drained.len() {
                    pending_pcm.extend_from_slice(&drained[skip..]);
                }
            } else {
                decoder_failed = true;
            }
        }
        if decoder_failed {
            decoder = None;
        }
        transcript.status = TranscriptStatus::Provisional;
        Ok(Self {
            owner,
            record,
            spool_path,
            spool: Some(spool),
            decoder,
            pending_pcm,
            processed_ms,
            transcript,
            transcriber,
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
        let Some(transcriber) = self.transcriber.clone() else {
            return Ok(None);
        };
        if let Some(decoder) = &mut self.decoder {
            match decoder.drain(Duration::from_millis(300)).await {
                Ok(samples) => self.pending_pcm.extend(samples),
                Err(_) => self.decoder = None,
            }
        }
        if self.pending_pcm.is_empty() {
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
        let mut new_utterances = Vec::with_capacity(window.utterances.len());
        for mut utterance in window.utterances {
            utterance.start_ms += self.processed_ms;
            utterance.end_ms += self.processed_ms;
            for word in &mut utterance.words {
                word.start_ms += self.processed_ms;
                word.end_ms += self.processed_ms;
            }
            new_utterances.push(utterance.clone());
            self.transcript.utterances.push(utterance);
        }
        if self.transcript.language.is_none() {
            self.transcript.language = window.language;
        }
        self.transcript.status = TranscriptStatus::Provisional;
        self.processed_ms += u64::try_from(new_pcm.len() * 1000 / 16_000).unwrap_or(0);
        state
            .store
            .publish_provisional_transcript(self.owner, self.record.id, &self.transcript)
            .await
            .map_err(|error| error.to_string())?;
        if sap_domain::RollingCorrectionConfig::from_policy(&self.record.policy).enabled
            && let Err(error) = state
                .store
                .record_live_turns(self.owner, self.record.id, &new_utterances)
                .await
        {
            tracing::warn!(%error, "rolling correction trigger failed");
        }
        Ok(Some((self.transcript.clone(), new_pcm)))
    }
}

pub(crate) async fn validate_draft(
    state: &AppState,
    owner: ResourceOwner,
    record: &sap_store::SessionRecord,
    draft: &DraftAnnotation,
) -> Result<(), String> {
    let chunks = state
        .store
        .list_session_chunks(owner, record.id)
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
