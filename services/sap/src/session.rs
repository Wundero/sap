use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use sap_domain::{
    DraftAnnotation, DraftMode, LanguageSource, ModelPurpose, ResourceOwner, SessionId,
    TrackRelationship, Transcript, TranscriptStatus, Utterance, validate_track_relationships,
};
use sap_processing::{
    AudioInput, BuiltPipeline, LoudnessConfig, PcmSpeech, StreamingAudioDecoder, TranscribePolicy,
    Transcriber, annotate_keyterms, apply_language_review_flag, audio_duration_ms,
    check_pcm_speech, decode_pcm16k, ensure_model_provenance, is_below_silence_floor,
    is_stock_phrase, mark_uncertain, merge_language_evidence, merge_model_provenance,
    pcm16k_to_wav, postprocess_transcript,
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
    #[schema(value_type = crate::wire::TranscribePolicy)]
    policy: Value,
    #[serde(default)]
    #[schema(value_type = Option<crate::wire::RollingCorrectionConfig>)]
    rolling_correction: Option<Value>,
    #[serde(default)]
    #[schema(inline)]
    track_relationships: Vec<TrackRelationship>,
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
    let user_ref = caller.user_ref().map(str::to_owned);
    if state.scheduling.live_enabled() && !state.scheduling.live_available() {
        state.scheduling.record_live_capacity_refusal();
        return Err(ApiError::Unavailable("live capacity is full".into()));
    }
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
    validate_track_relationships(&request.track_relationships).map_err(ApiError::BadRequest)?;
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
    sap_processing::normalize_policy_json(&mut policy).map_err(ApiError::BadRequest)?;
    let requirements = crate::compliance::resolve_policy(&state, &caller, &mut policy).await?;
    crate::speaker_sources::validate_policy(&state, owner, &mut policy, &requirements).await?;
    crate::compliance::validate_backends(&state, caller.tenant_id, &requirements).await?;
    let expected_cost = crate::spend::expected_live_cost(&state, owner.tenant_id).await;
    let Some(key) = key else {
        let mut audit_records =
            crate::audit::plan_session_audit(&state, &requirements, &policy, None, None, None)
                .await?;
        let reservation = crate::quotas::Reservation::create_with_cost(
            &state,
            owner,
            user_ref.as_deref(),
            "concurrent_live_sessions",
            1,
            86_400,
            expected_cost,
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
                &request.track_relationships,
            )
            .await?;
        if let Some(user_ref) = user_ref.as_deref()
            && let Err(error) = state.store.set_session_user_ref(owner, id, user_ref).await
        {
            let _ = state.store.delete_recording(owner, recording_id).await;
            return Err(error.into());
        }
        for record in &mut audit_records {
            record.session_id = Some(id);
        }
        if let Err(error) = crate::audit::append_session_audit(&state, owner, &audit_records).await
        {
            let _ = state.store.delete_recording(owner, recording_id).await;
            return Err(error);
        }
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
            "track_relationships": request.track_relationships,
        }))
        .into_response());
    };

    let id = SessionId::new();
    let recording_id = sap_domain::RecordingId::new();
    let reservation_id = Uuid::now_v7();
    let audit_records =
        crate::audit::plan_session_audit(&state, &requirements, &policy, None, Some(id), None)
            .await?;
    let sinks = state.audit.sink_names();
    let track_relationships = request.track_relationships;
    let result = state
        .store
        .idempotent(owner, "sessions.create", &key, &fingerprint, |tx| {
            let destination = destination.clone();
            let policy = policy.clone();
            let track_relationships = track_relationships.clone();
            let audit_records = audit_records.clone();
            let sinks = sinks.clone();
            let user_ref = user_ref.clone();
            Box::pin(async move {
                sap_store::reserve_quota_in_tx_with_spend(
                    tx,
                    reservation_id,
                    owner,
                    user_ref.as_deref(),
                    &[sap_store::QuotaRequest {
                        dimension: "concurrent_live_sessions".into(),
                        amount: 1,
                    }],
                    86_400,
                    expected_cost,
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
                    &track_relationships,
                )
                .await?;
                if let Some(user_ref) = user_ref.as_deref() {
                    sap_store::set_session_user_ref_tx(tx, owner, id, user_ref).await?;
                }
                sap_store::append_model_audit_tx(tx, owner, &audit_records, &sinks).await?;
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
                    "track_relationships": track_relationships,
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
        "track_relationships": record.track_relationships,
    })))
}

#[utoipa::path(
    get,
    path = "/v1/sessions/{session_id}/transcript",
    operation_id = "getSessionTranscript",
    tag = "sessions",
    summary = "Get a session transcript",
    params(("session_id" = Uuid, Path), crate::recordings::EchoQuery),
    responses((status = 200, description = "Successful response", body = crate::wire::SessionTranscript))
)]
pub(crate) async fn get_transcript(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(session_id): Path<Uuid>,
    Query(query): Query<crate::recordings::EchoQuery>,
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
    let provisional_tracks = state
        .store
        .get_session_provisional_transcripts(owner, id)
        .await?;
    let include_echo = query.include_echo.unwrap_or(false);
    let transcripts: Vec<_> = transcripts
        .into_iter()
        .map(|mut entry| {
            entry.transcript = entry.transcript.view(include_echo);
            entry
        })
        .collect();
    let transcript = transcripts.first().map(|entry| entry.transcript.clone());
    Ok(Json(json!({
        "session_id": id,
        "status": record.status,
        "final_job_id": record.final_job_id,
        "settings_version": record.policy.get("settings_version"),
        "transcript": transcript,
        "transcripts": transcripts.into_iter().map(|entry| json!({
            "stream_id": entry.stream_id,
            "channel_index": entry.channel_index,
            "transcript": entry.transcript,
        })).collect::<Vec<_>>(),
        "provisional": provisional,
        "provisional_transcripts": provisional_tracks.into_iter().map(|entry| json!({
            "stream_id": entry.stream_id,
            "channel_index": entry.channel_index,
            "transcript": entry.transcript,
        })).collect::<Vec<_>>(),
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
    let expires_at = caller
        .grant()
        .map(|grant| tokio::time::Instant::now() + grant.expires_in);
    let user_ref = caller.user_ref().map(str::to_owned);
    crate::recording_stream::attach_session_stream(
        state, owner, path, query, upgrade, expires_at, user_ref,
    )
    .await
}

/// Returns the remote owner node when this gateway must forward `session_id`, or
/// `None` when this node owns the session or clustering is inactive.
pub(crate) async fn cluster_session_owner(
    state: &AppState,
    session_id: SessionId,
) -> Result<Option<sap_cluster::NodeId>, ApiError> {
    let Some(cluster) = &state.cluster else {
        return Ok(None);
    };
    let Some(pipeline) = &state.pipeline else {
        return Ok(None);
    };
    let required = pipeline.required_models().await;
    if required.is_empty() {
        return Ok(None);
    }
    let required: Vec<_> = required.into_iter().collect();
    let route = cluster
        .route_session(&session_id.to_string(), &required, sap_cluster::unix_ms())
        .map_err(|error| ApiError::Unavailable(error.to_string()))?;
    let primary = route.primary().cloned();
    if primary.as_ref() != Some(&cluster.node_id()) {
        return Ok(primary);
    }
    Ok(None)
}

/// Requires this node to be the cluster owner for `session_id` (used on forwarded owners).
pub(crate) async fn require_local_cluster_owner(
    state: &AppState,
    session_id: SessionId,
) -> Result<(), ApiError> {
    if cluster_session_owner(state, session_id).await?.is_some() {
        return Err(ApiError::Unavailable(format!(
            "session {session_id} is routed to another cluster node"
        )));
    }
    Ok(())
}

pub(crate) async fn send<S: crate::forward::LiveSocket>(
    socket: &mut S,
    value: Value,
) -> Result<(), ()> {
    socket.send(Message::Text(value.to_string().into())).await
}

pub(crate) async fn send_reconnect<S: crate::forward::LiveSocket>(socket: &mut S) {
    if send(socket, crate::shutdown::reconnect_message())
        .await
        .is_ok()
    {
        let _ = socket.send(Message::Close(None)).await;
    }
}

pub(crate) async fn warn_spend_limit_and_close<S: crate::forward::LiveSocket>(
    socket: &mut S,
    reset_at: &str,
) {
    if send(
        socket,
        json!({
            "type": "warning",
            "code": "spend_limit_exceeded",
            "message": "spend limit reached; closing session",
            "reset_at": reset_at,
        }),
    )
    .await
    .is_ok()
    {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let _ = socket.send(Message::Close(None)).await;
    }
}

pub(crate) async fn close_for_inactive_tenant<S: crate::forward::LiveSocket>(socket: &mut S) {
    if send(
        socket,
        json!({
            "type": "error",
            "code": "tenant_inactive",
            "message": "tenant is not active",
            "fatal": true,
        }),
    )
    .await
    .is_ok()
    {
        let _ = socket.send(Message::Close(None)).await;
    }
}

type TrackKey = (u16, u16);

/// One live transcript update produced for a stream/channel.
pub(crate) struct LiveUpdate {
    pub(crate) stream_id: u16,
    pub(crate) channel_index: u16,
    pub(crate) transcript: Transcript,
    pub(crate) new_pcm: Vec<i16>,
}

fn filter_live_transcript(
    transcript: &mut Transcript,
    keyterms: Option<&[sap_domain::KeytermEntry]>,
    enabled: bool,
    no_speech_evidence: bool,
) {
    if enabled {
        sap_processing::filter_transcript(transcript, keyterms, no_speech_evidence);
    }
}

fn filter_live_transcript_and_completed(
    transcript: &mut Transcript,
    completed: &mut [Utterance],
    keyterms: Option<&[sap_domain::KeytermEntry]>,
    enabled: bool,
    no_speech_evidence: bool,
) {
    if !enabled {
        return;
    }
    filter_live_transcript(transcript, keyterms, enabled, no_speech_evidence);
    for utterance in completed {
        if let Some(filtered) = transcript
            .utterances
            .iter()
            .find(|candidate| candidate.id == utterance.id)
        {
            *utterance = filtered.clone();
        }
    }
}

/// Target duration of one coalesced live cache object (10 s of 16 kHz PCM).
const CACHE_SEGMENT_SAMPLES: usize = 16_000 * 10;

struct OpenCacheSegment {
    start_sample: u64,
    samples: Vec<i16>,
}

struct TrackAudioCache {
    store: sap_store::Store,
    audio_store: Arc<dyn sap_audio_store::AudioStore>,
    owner: ResourceOwner,
    session_id: SessionId,
    stream_id: u16,
    channel_index: u16,
    next_sample: u64,
    open: Option<OpenCacheSegment>,
}

impl TrackAudioCache {
    fn new(
        store: sap_store::Store,
        audio_store: Arc<dyn sap_audio_store::AudioStore>,
        owner: ResourceOwner,
        session_id: SessionId,
        stream_id: u16,
        channel_index: u16,
        next_sample: u64,
    ) -> Self {
        Self {
            store,
            audio_store,
            owner,
            session_id,
            stream_id,
            channel_index,
            next_sample,
            open: None,
        }
    }

    async fn push(&mut self, start_sample: u64, samples: &[i16]) -> Result<(), String> {
        if samples.is_empty() {
            return Ok(());
        }
        let mut start = start_sample;
        let mut slice = samples;
        if start < self.next_sample {
            let skip = usize::try_from(self.next_sample - start).unwrap_or(usize::MAX);
            if skip >= slice.len() {
                return Ok(());
            }
            slice = &slice[skip..];
            start = self.next_sample;
        }
        if start != self.next_sample {
            return Err(format!(
                "cache sample gap: expected {}, got {start}",
                self.next_sample
            ));
        }
        let sample_count = u64::try_from(slice.len()).map_err(|error| error.to_string())?;
        self.next_sample = start
            .checked_add(sample_count)
            .ok_or_else(|| "cache sample offset overflow".to_owned())?;
        if let Some(open) = &self.open {
            let open_end = open
                .start_sample
                .checked_add(u64::try_from(open.samples.len()).unwrap_or(u64::MAX));
            if open_end != Some(start) {
                return Err("cache open segment is not contiguous".into());
            }
        } else {
            self.open = Some(OpenCacheSegment {
                start_sample: start,
                samples: Vec::new(),
            });
        }
        self.open
            .as_mut()
            .expect("open cache segment")
            .samples
            .extend_from_slice(slice);
        while let Some((segment_start, segment_samples)) = self.open.as_ref().and_then(|open| {
            (open.samples.len() >= CACHE_SEGMENT_SAMPLES).then(|| {
                (
                    open.start_sample,
                    open.samples[..CACHE_SEGMENT_SAMPLES].to_vec(),
                )
            })
        }) {
            self.write_segment(segment_start, &segment_samples).await?;
            let empty = {
                let open = self.open.as_mut().expect("open cache segment");
                open.samples.drain(..CACHE_SEGMENT_SAMPLES);
                open.start_sample = segment_start
                    .checked_add(u64::try_from(CACHE_SEGMENT_SAMPLES).unwrap_or(u64::MAX))
                    .ok_or_else(|| "cache sample offset overflow".to_owned())?;
                open.samples.is_empty()
            };
            if empty {
                self.open = None;
            }
        }
        Ok(())
    }

    async fn flush(&mut self) -> Result<(), String> {
        let Some(open) = &self.open else {
            return Ok(());
        };
        if open.samples.is_empty() {
            return Ok(());
        }
        self.write_segment(open.start_sample, &open.samples).await
    }

    async fn write_segment(&self, start_sample: u64, samples: &[i16]) -> Result<(), String> {
        if samples.is_empty() {
            return Ok(());
        }
        let sample_count = u64::try_from(samples.len()).map_err(|error| error.to_string())?;
        let end_sample = start_sample
            .checked_add(sample_count)
            .ok_or_else(|| "cache sample offset overflow".to_owned())?;
        let key = format!(
            "sessions/{}/cache/{}/{}/{start_sample:020}.pcm",
            self.session_id, self.stream_id, self.channel_index
        );
        let mut bytes = Vec::with_capacity(samples.len().saturating_mul(2));
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let mut reader: &[u8] = &bytes;
        let stored = self
            .audio_store
            .put(&key, &mut reader)
            .await
            .map_err(|error| error.to_string())?;
        let size_bytes = i64::try_from(stored.size).map_err(|error| error.to_string())?;
        match self
            .store
            .add_session_audio_cache_segment(
                self.owner,
                self.session_id,
                self.stream_id,
                self.channel_index,
                start_sample,
                end_sample,
                &key,
                size_bytes,
            )
            .await
        {
            Ok(true) => Ok(()),
            Ok(false) => {
                let _ = self.audio_store.delete(&key).await;
                Err("session audio cache segment was not recorded".into())
            }
            Err(error) => {
                let _ = self.audio_store.delete(&key).await;
                Err(error.to_string())
            }
        }
    }
}

struct LiveTrack {
    spool_path: std::path::PathBuf,
    spool_started_at: std::time::SystemTime,
    spool_bytes: u64,
    spool: Option<tokio::fs::File>,
    decoder: Option<StreamingAudioDecoder>,
    pending_pcm: Vec<i16>,
    processed_samples: u64,
    transcript: Transcript,
    session: Option<Box<dyn sap_processing::StreamingSession>>,
    utterance: Option<usize>,
    next_utterance_start_ms: u64,
    first_chunk_at: Option<std::time::Instant>,
    first_words_recorded: bool,
    last_audited_removals: sap_domain::InventedTextRemovals,
    cache: Option<TrackAudioCache>,
}

impl LiveTrack {
    fn apply_events(
        &mut self,
        events: Vec<sap_processing::StreamEvent>,
        end_ms: u64,
    ) -> Vec<sap_domain::Utterance> {
        let mut completed = Vec::new();
        for event in events {
            match event {
                sap_processing::StreamEvent::Partial { text } => {
                    self.set_utterance_text(text, end_ms);
                }
                sap_processing::StreamEvent::Final { text, language } => {
                    self.set_utterance_text(text, end_ms);
                    if let Some(language) = &language
                        && let Some(index) = self.utterance
                        && let Some(utterance) = self.transcript.utterances.get_mut(index)
                    {
                        utterance.language = Some(language.clone());
                        utterance.language_confidence = Some(1.0);
                        utterance.language_source = Some(LanguageSource::Detected);
                    }
                    if self.transcript.language.is_none() {
                        self.transcript.language = language;
                    }
                }
                sap_processing::StreamEvent::TurnEnd => {
                    if let Some(index) = self.utterance.take()
                        && let Some(utterance) = self.transcript.utterances.get_mut(index)
                    {
                        utterance.end_ms = utterance.end_ms.max(end_ms);
                        completed.push(utterance.clone());
                    }
                    self.next_utterance_start_ms = end_ms;
                }
            }
        }
        self.transcript.update_language_summary();
        completed
    }

    fn set_utterance_text(&mut self, text: String, end_ms: u64) {
        if let Some(index) = self.utterance
            && let Some(utterance) = self.transcript.utterances.get_mut(index)
        {
            utterance.text = text;
            utterance.end_ms = utterance.end_ms.max(end_ms);
            return;
        }
        let start_ms = self.next_utterance_start_ms.min(end_ms);
        self.transcript.utterances.push(sap_domain::Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms,
            end_ms: end_ms.max(start_ms),
            text,
            speaker: None,
            words: Vec::new(),
            agreement_score: None,
            confidence_score: None,
            flag_reasons: Vec::new(),
            flagged_for_review: false,
            contested_spans: Vec::new(),
            keyterms: Vec::new(),
            echo: None,
            language: None,
            language_confidence: None,
            language_source: None,
        });
        self.utterance = Some(self.transcript.utterances.len() - 1);
    }

    fn transcript_text(&self) -> String {
        self.transcript
            .utterances
            .iter()
            .map(|utterance| utterance.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }

    async fn push_encoded(&mut self, bytes: &[u8]) {
        if let Some(spool) = &mut self.spool {
            if tokio::io::AsyncWriteExt::write_all(spool, bytes)
                .await
                .is_err()
            {
                self.spool = None;
            } else {
                self.spool_bytes = self.spool_bytes.saturating_add(bytes.len() as u64);
            }
        }
        let LiveTrack {
            decoder,
            pending_pcm,
            ..
        } = self;
        if let Some(active) = decoder {
            let failed = active
                .push_with(bytes, |samples| pending_pcm.extend(samples))
                .await
                .is_err();
            if failed {
                *decoder = None;
            }
        }
    }
}

pub(crate) struct LiveSession {
    store: sap_store::Store,
    owner: ResourceOwner,
    record: sap_store::SessionRecord,
    user_ref: Option<String>,
    policy: TranscribePolicy,
    pipeline: Option<Arc<BuiltPipeline>>,
    transcriber: Option<Arc<dyn Transcriber>>,
    tracks: HashMap<TrackKey, LiveTrack>,
    audio_store: Option<Arc<dyn sap_audio_store::AudioStore>>,
    cache_enabled: bool,
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        for track in self.tracks.values() {
            let _ = std::fs::remove_file(&track.spool_path);
            if track.spool_bytes > 0
                && let Ok(handle) = tokio::runtime::Handle::try_current()
            {
                let store = self.store.clone();
                let owner = self.owner;
                let user_ref = self.user_ref.clone();
                let session_id = self.record.id.0;
                let bytes = track.spool_bytes;
                let started = chrono::DateTime::<chrono::Utc>::from(track.spool_started_at)
                    .to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
                let ended = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
                let key = format!("temporary_disk:live:{session_id}:{}", uuid::Uuid::now_v7());
                handle.spawn(async move {
                    if let Err(error) = store
                        .record_temporary_disk_usage(&sap_store::TemporaryDiskUsage {
                            owner,
                            user_ref,
                            job_id: None,
                            session_id: Some(session_id),
                            recording_id: None,
                            bytes,
                            started_at: started,
                            ended_at: ended,
                            idempotency_key: Some(key),
                            machine: None,
                        })
                        .await
                    {
                        tracing::warn!(%error, "temporary disk metering failed");
                    }
                });
            }
        }
    }
}

fn consume_replay_samples(
    samples: &[i16],
    decoded_samples: &mut u64,
    processed_samples: u64,
    cache_start: Option<u64>,
    pending_pcm: &mut Vec<i16>,
    cache_backfill: &mut Vec<i16>,
) {
    let start = *decoded_samples;
    let end = start.saturating_add(u64::try_from(samples.len()).unwrap_or(u64::MAX));
    if end > processed_samples {
        let offset = usize::try_from(processed_samples.saturating_sub(start)).unwrap_or(usize::MAX);
        if offset < samples.len() {
            pending_pcm.extend_from_slice(&samples[offset..]);
        }
    }
    if let Some(cache_start) = cache_start
        && cache_start < processed_samples
    {
        let from = usize::try_from(cache_start.saturating_sub(start)).unwrap_or(usize::MAX);
        let to = usize::try_from(processed_samples.saturating_sub(start))
            .unwrap_or(usize::MAX)
            .min(samples.len());
        if from < to {
            cache_backfill.extend_from_slice(&samples[from..to]);
        }
    }
    *decoded_samples = end;
}

async fn restore_track_stream(
    audio_store: Option<&dyn sap_audio_store::AudioStore>,
    chunk_keys: &[String],
    spool: &mut tokio::fs::File,
    processed_samples: u64,
    cache_start: Option<u64>,
) -> Result<(Option<StreamingAudioDecoder>, Vec<i16>, Vec<i16>), String> {
    let mut decoder = StreamingAudioDecoder::new().ok();
    let mut decoder_failed = false;
    let mut pending_pcm = Vec::new();
    let mut cache_backfill = Vec::new();
    let mut decoded_samples = 0_u64;
    if let Some(audio_store) = audio_store {
        for key in chunk_keys {
            let Ok(mut reader) = audio_store.get(key).await else {
                continue;
            };
            let mut buffer = vec![0_u8; 64 * 1024];
            loop {
                let read = match tokio::io::AsyncReadExt::read(&mut reader, &mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => read,
                };
                let bytes = &buffer[..read];
                tokio::io::AsyncWriteExt::write_all(spool, bytes)
                    .await
                    .map_err(|error| error.to_string())?;
                if !decoder_failed && let Some(active) = &mut decoder {
                    let result = active
                        .push_with(bytes, |samples| {
                            consume_replay_samples(
                                &samples,
                                &mut decoded_samples,
                                processed_samples,
                                cache_start,
                                &mut pending_pcm,
                                &mut cache_backfill,
                            );
                        })
                        .await;
                    if result.is_err() {
                        decoder_failed = true;
                    }
                }
            }
        }
    }
    // Keep the input open: the session goes on feeding this decoder, and a closed one would
    // silently drop everything said after the reconnect. Nothing marks the end of the
    // replayed audio, so stop once the decoder has been quiet for a while.
    if !decoder_failed
        && !chunk_keys.is_empty()
        && let Some(active) = &mut decoder
    {
        loop {
            match active.drain(Duration::from_millis(300)).await {
                Ok(samples) if samples.is_empty() => break,
                Ok(samples) => {
                    consume_replay_samples(
                        &samples,
                        &mut decoded_samples,
                        processed_samples,
                        cache_start,
                        &mut pending_pcm,
                        &mut cache_backfill,
                    );
                }
                Err(_) => {
                    decoder_failed = true;
                    break;
                }
            }
        }
    }
    if decoder_failed {
        Ok((None, Vec::new(), Vec::new()))
    } else {
        Ok((decoder, pending_pcm, cache_backfill))
    }
}

impl LiveSession {
    pub(crate) async fn new(
        state: &AppState,
        owner: ResourceOwner,
        record: sap_store::SessionRecord,
    ) -> Result<Self, String> {
        let mut policy: TranscribePolicy =
            serde_json::from_value(record.policy.clone()).unwrap_or_default();
        policy
            .normalize_expected_languages()
            .map_err(|error| format!("invalid session policy: {error}"))?;
        let mut policy = policy.resolved();
        crate::apply_tenant_batch_isolation(&mut policy, owner);
        let requirements = state
            .compliance
            .requirements_for_policy(&record.policy)
            .await;
        state
            .compliance
            .check_profiles(&requirements)
            .map_err(|error| error.to_string())?;
        let subject_ref = state
            .store
            .session_user_ref(owner, record.id)
            .await
            .unwrap_or(None);
        let (transcriber, pipeline) = match &state.pipeline {
            Some(runtime) => {
                let built = runtime
                    .pipeline_for(&requirements)
                    .await
                    .map_err(|error| format!("compliance policy: {error}"))?;
                let audit_policy = crate::audit::policy_with_filter_flag(
                    &record.policy,
                    state.effective_filter_invented_text().await,
                );
                let records = crate::audit::pipeline_audit_records(
                    &built.bindings,
                    Some(runtime.window_ms()),
                    state.compliance.embedder.is_some(),
                    &requirements,
                    &audit_policy,
                    &subject_ref,
                    Some(record.id),
                    None,
                );
                crate::audit::ensure_audit_current(state, owner, Some(record.id), None, &records)
                    .await
                    .map_err(|error| error.to_string())?;
                (Some(built.asr.clone()), Some(built.clone()))
            }
            None => {
                let records = crate::audit::plan_session_audit(
                    state,
                    &requirements,
                    &record.policy,
                    subject_ref.clone(),
                    Some(record.id),
                    None,
                )
                .await
                .map_err(|error| error.to_string())?;
                crate::audit::ensure_audit_current(state, owner, Some(record.id), None, &records)
                    .await
                    .map_err(|error| error.to_string())?;
                (state.live_transcriber.clone(), None)
            }
        };
        let provisional = state
            .store
            .get_session_provisional_transcripts(owner, record.id)
            .await
            .unwrap_or_default();
        let mut progress: HashMap<TrackKey, (Transcript, Option<u64>)> = HashMap::new();
        for entry in provisional {
            let key = match (entry.stream_id, entry.channel_index) {
                (Some(stream_id), Some(channel_index)) => (stream_id, channel_index),
                _ => (0, 0),
            };
            progress.insert(key, (entry.transcript, entry.processed_samples));
        }
        let chunks = state
            .store
            .list_session_chunks(owner, record.id)
            .await
            .unwrap_or_default();
        let mut grouped: HashMap<TrackKey, Vec<sap_store::SessionChunk>> = HashMap::new();
        for chunk in chunks {
            grouped
                .entry((chunk.stream_id, chunk.channel_index))
                .or_default()
                .push(chunk);
        }
        let mut keys: std::collections::BTreeSet<TrackKey> = grouped.keys().copied().collect();
        keys.extend(progress.keys().copied());
        let cache_enabled =
            sap_domain::RollingCorrectionConfig::from_policy(&record.policy).enabled;
        let audio_store = state.audio_stores.get(&record.destination);
        let mut tracks = HashMap::new();
        for key in keys {
            let (mut transcript, stored_processed) = progress.remove(&key).unwrap_or((
                Transcript {
                    invented_text_removed: Default::default(),
                    skipped_audio_ms: 0,
                    speech_disagreements: Vec::new(),
                    second_check_model_ms: None,
                    language_evidence: None,
                    status: TranscriptStatus::Provisional,
                    language: None,
                    utterances: Vec::new(),
                    model_provenance: Vec::new(),
                    skipped_speaker_ids: Vec::new(),
                    warnings: Vec::new(),
                    languages: Vec::new(),
                },
                None,
            ));
            transcript.status = TranscriptStatus::Provisional;
            let legacy_processed = transcript
                .utterances
                .last()
                .map_or(0, |utterance| utterance.end_ms.saturating_mul(16));
            let processed_samples = stored_processed.unwrap_or(legacy_processed);
            let spool_path = std::env::temp_dir().join(format!(
                "sap-live-{}-{}-{}-{}.audio",
                record.id,
                key.0,
                key.1,
                uuid::Uuid::new_v4()
            ));
            let mut spool = tokio::fs::File::create(&spool_path)
                .await
                .map_err(|error| error.to_string())?;
            let chunk_keys: Vec<String> = grouped
                .remove(&key)
                .unwrap_or_default()
                .into_iter()
                .map(|chunk| chunk.object_key)
                .collect();
            let cache_end = if cache_enabled {
                state
                    .store
                    .session_audio_cache_end(owner, record.id, key.0, key.1)
                    .await
                    .map_err(|error| error.to_string())?
            } else {
                None
            };
            let cache_start = cache_end.filter(|end| *end <= processed_samples);
            let (decoder, pending_pcm, cache_backfill) = restore_track_stream(
                audio_store.as_deref(),
                &chunk_keys,
                &mut spool,
                processed_samples,
                cache_start,
            )
            .await?;
            let base_ms = samples_to_ms(processed_samples);
            let mut cache = if cache_enabled {
                audio_store.as_ref().map(|audio_store| {
                    TrackAudioCache::new(
                        state.store.clone(),
                        Arc::clone(audio_store),
                        owner,
                        record.id,
                        key.0,
                        key.1,
                        cache_end.unwrap_or(processed_samples),
                    )
                })
            } else {
                None
            };
            if let (Some(active), Some(start)) = (cache.as_mut(), cache_start)
                && !cache_backfill.is_empty()
            {
                let result = async {
                    active.push(start, &cache_backfill).await?;
                    active.flush().await
                }
                .await;
                if let Err(error) = result {
                    tracing::debug!(%error, "live cache backfill failed");
                    cache = None;
                }
            }
            tracks.insert(
                key,
                LiveTrack {
                    last_audited_removals: Default::default(),
                    spool_path,
                    spool_started_at: std::time::SystemTime::now(),
                    spool_bytes: 0,
                    spool: Some(spool),
                    decoder,
                    pending_pcm,
                    processed_samples,
                    transcript,
                    session: None,
                    utterance: None,
                    next_utterance_start_ms: base_ms,
                    first_chunk_at: None,
                    first_words_recorded: false,
                    cache,
                },
            );
        }
        Ok(Self {
            store: state.store.clone(),
            owner,
            record,
            user_ref: subject_ref,
            policy,
            pipeline,
            transcriber,
            tracks,
            audio_store,
            cache_enabled,
        })
    }

    async fn ensure_track(&mut self, key: TrackKey) -> Result<&mut LiveTrack, String> {
        if !self.tracks.contains_key(&key) {
            let spool_path = std::env::temp_dir().join(format!(
                "sap-live-{}-{}-{}-{}.audio",
                self.record.id,
                key.0,
                key.1,
                uuid::Uuid::new_v4()
            ));
            let spool = tokio::fs::File::create(&spool_path)
                .await
                .map_err(|error| error.to_string())?;
            let cache = if self.cache_enabled {
                self.audio_store.as_ref().map(|audio_store| {
                    TrackAudioCache::new(
                        self.store.clone(),
                        Arc::clone(audio_store),
                        self.owner,
                        self.record.id,
                        key.0,
                        key.1,
                        0,
                    )
                })
            } else {
                None
            };
            self.tracks.insert(
                key,
                LiveTrack {
                    last_audited_removals: Default::default(),
                    spool_path,
                    spool_started_at: std::time::SystemTime::now(),
                    spool_bytes: 0,
                    spool: Some(spool),
                    decoder: StreamingAudioDecoder::new().ok(),
                    pending_pcm: Vec::new(),
                    processed_samples: 0,
                    transcript: Transcript {
                        invented_text_removed: Default::default(),
                        skipped_audio_ms: 0,
                        speech_disagreements: Vec::new(),
                        second_check_model_ms: None,
                        language_evidence: None,
                        status: TranscriptStatus::Provisional,
                        language: None,
                        utterances: Vec::new(),
                        model_provenance: Vec::new(),
                        skipped_speaker_ids: Vec::new(),
                        warnings: Vec::new(),
                        languages: Vec::new(),
                    },
                    session: None,
                    utterance: None,
                    next_utterance_start_ms: 0,
                    first_chunk_at: None,
                    first_words_recorded: false,
                    cache,
                },
            );
        }
        self.tracks
            .get_mut(&key)
            .ok_or_else(|| "live track disappeared".to_owned())
    }

    pub(crate) async fn push_chunk(
        &mut self,
        stream_id: u16,
        channel_index: u16,
        bytes: &[u8],
    ) -> Result<(), String> {
        let track = self.ensure_track((stream_id, channel_index)).await?;
        if track.first_chunk_at.is_none() {
            track.first_chunk_at = Some(std::time::Instant::now());
        }
        track.push_encoded(bytes).await;
        Ok(())
    }

    pub(crate) async fn publish_track(
        &mut self,
        state: &AppState,
        stream_id: u16,
        channel_index: u16,
    ) -> Result<Option<LiveUpdate>, String> {
        let Some(transcriber) = self.transcriber.clone() else {
            return Ok(None);
        };
        let pipeline = self.pipeline.clone();
        let owner = self.owner;
        let record_id = self.record.id;
        let user_ref = self.user_ref.clone();
        let Some(track) = self.tracks.get_mut(&(stream_id, channel_index)) else {
            return Ok(None);
        };
        let streaming = transcriber.supports_streaming();
        if let Some(decoder) = &mut track.decoder {
            match decoder.drain(Duration::from_millis(300)).await {
                Ok(samples) => track.pending_pcm.extend(samples),
                Err(_) => track.decoder = None,
            }
        }
        if track.pending_pcm.is_empty() {
            if let Some(spool) = &mut track.spool {
                let _ = tokio::io::AsyncWriteExt::flush(spool).await;
            }
            let bytes = tokio::fs::read(&track.spool_path)
                .await
                .map_err(|error| error.to_string())?;
            let pcm = decode_pcm16k(&bytes, &self.record.media_type)
                .await
                .map_err(|error| error.to_string())?;
            track
                .pending_pcm
                .extend_from_slice(remaining_samples(&pcm, track.processed_samples));
        }
        let minimum_samples = if streaming { 1 } else { 8_000 };
        if track.pending_pcm.len() < minimum_samples {
            return Ok(None);
        }
        let new_pcm = std::mem::take(&mut track.pending_pcm);
        let start_samples = track.processed_samples;
        let base_ms = samples_to_ms(track.processed_samples);
        let end_samples = track
            .processed_samples
            .checked_add(u64::try_from(new_pcm.len()).unwrap_or(u64::MAX))
            .ok_or_else(|| "processed sample count overflow".to_owned())?;
        let end_ms = samples_to_ms(end_samples);
        let new_audio_seconds = new_pcm.len() as f64 / 16_000.0;
        let attribution = sap_telemetry::MeasurementAttribution {
            tenant_id: Some(owner.tenant_id.0),
            app_id: Some(owner.app_id.0),
            user_ref,
            session_id: Some(record_id.0),
            resource_kind: Some("session".into()),
            resource_id: Some(record_id.0),
            stage: Some("transcribe_live".into()),
            machine: Some(sap_telemetry::machine_id()),
            key_prefix: Some(format!(
                "live:{}:{stream_id}:{channel_index}:{start_samples}",
                record_id.0
            )),
            ..sap_telemetry::MeasurementAttribution::default()
        };
        let mut usage_audio_seconds = None;
        let language = self
            .policy
            .language
            .clone()
            .or_else(|| track.transcript.language.clone())
            .or_else(|| crate::lid::detect(&track.transcript_text()));
        let mut new_utterances = Vec::new();
        if streaming {
            if let Some(warning) =
                sap_processing::expected_languages_ignored_warning("live streaming", &self.policy)
                && !track.transcript.warnings.contains(&warning)
            {
                track.transcript.warnings.push(warning);
            }
            sap_processing::append_keyterm_and_prompt_ignored_warnings(
                &mut track.transcript,
                "live streaming",
                &self.policy,
            );
            if track.session.is_none() {
                match sap_telemetry::with_measurement_attribution(
                    attribution.clone(),
                    transcriber.open_stream(language.as_deref()),
                )
                .await
                {
                    Ok(session) => {
                        track.session = Some(session);
                        track.utterance = None;
                        track.next_utterance_start_ms = base_ms;
                    }
                    Err(error) => {
                        track.pending_pcm = new_pcm;
                        return Err(error.to_string());
                    }
                }
            }
            let events = match sap_telemetry::with_measurement_attribution(
                attribution.clone(),
                track
                    .session
                    .as_mut()
                    .expect("streaming session")
                    .push_pcm(&new_pcm),
            )
            .await
            {
                Ok(events) => events,
                Err(error) => {
                    track.session = None;
                    track.utterance = None;
                    track.pending_pcm = new_pcm;
                    return Err(error.to_string());
                }
            };
            let stream_base_key = format!(
                "network:model_call:live_stream:{}:{}:{}:{}:{}",
                self.record.id.0, stream_id, channel_index, start_samples, end_samples
            );
            record_live_model_network(
                state,
                self.owner,
                self.user_ref.as_deref(),
                self.record.id.0,
                transcriber.as_ref(),
                (new_pcm.len() * 2) as u64,
                serde_json::to_vec(&events)
                    .map(|value| value.len() as u64)
                    .unwrap_or(0),
                &stream_base_key,
            )
            .await;
            usage_audio_seconds = Some(new_audio_seconds);
            let should_filter = events.iter().any(|event| {
                matches!(
                    event,
                    sap_processing::StreamEvent::Final { .. }
                        | sap_processing::StreamEvent::TurnEnd
                )
            });
            new_utterances = track.apply_events(events, end_ms);
            let keyterms = self.policy.resolved().keyterms;
            filter_live_transcript_and_completed(
                &mut track.transcript,
                &mut new_utterances,
                keyterms.as_deref(),
                state.effective_filter_invented_text().await && should_filter,
                false,
            );
            annotate_keyterms(&mut track.transcript, self.policy.keyterms.as_deref());
            if track.transcript.language.is_none() {
                track.transcript.language = language.clone();
            }
            track.transcript.update_language_summary();
        } else {
            let duration_ms = samples_to_ms(new_pcm.len() as u64);
            let plan = plan_live_speech(
                &new_pcm,
                &state.effective_speech_second_check().await,
                base_ms,
            );
            if plan.silence {
                apply_live_window_metadata(&mut track.transcript, &plan, duration_ms, None, false);
            } else {
                let started = plan.second_check.then(std::time::Instant::now);
                let wav = pcm16k_to_wav(&new_pcm).map_err(|error| error.to_string())?;
                let policy = policy_with_detected_language(&self.policy, language.as_deref());
                let mut window = match sap_telemetry::with_measurement_attribution(
                    attribution.clone(),
                    transcriber.transcribe(
                        AudioInput {
                            bytes: &wav,
                            media_type: "audio/wav",
                        },
                        &policy,
                    ),
                )
                .await
                {
                    Ok(window) => window,
                    Err(error) => {
                        track.pending_pcm = new_pcm;
                        return Err(error.to_string());
                    }
                };
                usage_audio_seconds = Some(new_audio_seconds);
                let window_base_key = format!(
                    "network:model_call:live:{}:{}:{}:{}:{}",
                    self.record.id.0, stream_id, channel_index, start_samples, end_samples
                );
                record_live_model_network(
                    state,
                    self.owner,
                    self.user_ref.as_deref(),
                    self.record.id.0,
                    transcriber.as_ref(),
                    wav.len() as u64,
                    serde_json::to_vec(&window)
                        .map(|value| value.len() as u64)
                        .unwrap_or(0),
                    &window_base_key,
                )
                .await;
                let elapsed_ms = started.map(|started| {
                    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
                });
                ensure_model_provenance(&mut window, &transcriber.models(), ModelPurpose::Asr);
                filter_live_transcript(
                    &mut window,
                    policy.resolved().keyterms.as_deref(),
                    state.effective_filter_invented_text().await,
                    plan.second_check,
                );
                postprocess_transcript(&mut window, &policy);
                merge_language_evidence(
                    &mut track.transcript.language_evidence,
                    window.language_evidence.take(),
                );
                for warning in std::mem::take(&mut window.warnings) {
                    if !track.transcript.warnings.contains(&warning) {
                        track.transcript.warnings.push(warning);
                    }
                }
                let whole = window
                    .utterances
                    .iter()
                    .map(|utterance| utterance.text.trim())
                    .filter(|text| !text.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                let stock_dropped = plan.second_check && is_stock_phrase(&whole);
                if stock_dropped {
                    window.utterances.clear();
                }
                // Only update retry-sensitive metadata after transcription succeeds.
                apply_live_window_metadata(
                    &mut track.transcript,
                    &plan,
                    duration_ms,
                    elapsed_ms,
                    stock_dropped,
                );
                if plan.second_check && !stock_dropped {
                    mark_uncertain(&mut window);
                }
                merge_model_provenance(
                    &mut track.transcript.model_provenance,
                    window.model_provenance,
                );
                track
                    .transcript
                    .invented_text_removed
                    .add(window.invented_text_removed);
                for mut utterance in window.utterances {
                    utterance.start_ms += base_ms;
                    utterance.end_ms += base_ms;
                    for word in &mut utterance.words {
                        word.start_ms += base_ms;
                        word.end_ms += base_ms;
                    }
                    new_utterances.push(utterance.clone());
                    track.transcript.utterances.push(utterance);
                }
                if track.transcript.language.is_none() {
                    track.transcript.language = window.language;
                }
                track.transcript.update_language_summary();
            }
            apply_language_review_flag(&mut track.transcript);
        }
        ensure_model_provenance(
            &mut track.transcript,
            &transcriber.models(),
            ModelPurpose::Asr,
        );
        let cache_start = track.processed_samples;
        if let Some(cache) = track.cache.as_mut() {
            let result = match cache.push(cache_start, &new_pcm).await {
                Ok(()) if !new_utterances.is_empty() => cache.flush().await,
                other => other,
            };
            if let Err(error) = result {
                tracing::debug!(%error, "live decoded audio cache write failed");
                track.cache = None;
            }
        }
        track.transcript.status = TranscriptStatus::Provisional;
        track.processed_samples = end_samples;
        let live_mode = if streaming { "streaming" } else { "windowed" };
        let live_labels = [("sap.live.mode", live_mode)];
        if let Some(first_chunk_at) = track.first_chunk_at {
            let elapsed = first_chunk_at.elapsed().as_secs_f64();
            let has_words = track
                .transcript
                .utterances
                .iter()
                .any(|utterance| !utterance.text.trim().is_empty());
            if has_words && !track.first_words_recorded {
                track.first_words_recorded = true;
                sap_telemetry::record_histogram(
                    sap_telemetry::spec::SAP_LIVE_TIME_TO_FIRST_WORDS,
                    &live_labels,
                    elapsed,
                );
            }
            let audio_seconds = end_samples as f64 / 16_000.0;
            sap_telemetry::record_histogram(
                sap_telemetry::spec::SAP_LIVE_AUDIO_LAG,
                &live_labels,
                (elapsed - audio_seconds).max(0.0),
            );
        }
        let transcript = track.transcript.clone();
        let processed_samples = track.processed_samples;
        let usage = usage_audio_seconds.map(|seconds| {
            let provenance = transcriber.models().into_iter().next();
            let model = provenance.as_ref().map(|model| model.model.clone());
            let version = provenance.map(|model| model.version);
            sap_store::NewUsageRecord::new(
                self.owner,
                "transcribe_live",
                sap_domain::usage_dimensions::AUDIO_SECONDS,
                seconds,
                sap_domain::UsageQuality::Measured,
            )
            .key(format!(
                "transcribe_live:{}:{}:{}:{}-{}:audio_seconds",
                self.record.id.0, stream_id, channel_index, start_samples, end_samples
            ))
            .user_ref(self.user_ref.as_deref())
            .session(self.record.id.0)
            .stage(if streaming { "streaming" } else { "windowed" }, 1)
            .model(model, version)
        });
        let current_removals = track.transcript.invented_text_removed;
        let pending_audit = current_removals != track.last_audited_removals;
        let session_removals = pending_audit.then(|| {
            let mut total = sap_domain::InventedTextRemovals::default();
            for track in self.tracks.values() {
                total.add(track.transcript.invented_text_removed);
            }
            total
        });
        state
            .store
            .publish_provisional_transcript_track_with_usage(
                self.owner,
                self.record.id,
                stream_id,
                channel_index,
                processed_samples,
                &transcript,
                usage.as_ref(),
            )
            .await
            .map_err(|error| error.to_string())?;
        if let Some(removals) = session_removals {
            let requirements = state
                .compliance
                .requirements_for_policy(&self.record.policy)
                .await;
            match crate::audit::plan_session_audit(
                state,
                &requirements,
                &self.record.policy,
                None,
                Some(self.record.id),
                None,
            )
            .await
            {
                Ok(records) => {
                    let records = crate::audit::with_invented_text_removals(
                        &records,
                        removals,
                        state.effective_filter_invented_text().await,
                    );
                    match crate::audit::ensure_audit_current(
                        state,
                        self.owner,
                        Some(self.record.id),
                        None,
                        &records,
                    )
                    .await
                    {
                        Ok(_) => {
                            if let Some(track) = self.tracks.get_mut(&(stream_id, channel_index)) {
                                track.last_audited_removals = current_removals;
                            }
                        }
                        Err(error) => tracing::warn!(
                            %error,
                            "failed to append live invented-text audit counts"
                        ),
                    }
                }
                Err(error) => tracing::warn!(
                    %error,
                    "failed to plan live invented-text audit counts"
                ),
            }
        }
        if sap_domain::RollingCorrectionConfig::from_policy(&self.record.policy).enabled {
            match state
                .store
                .record_live_turns_limited(
                    self.owner,
                    self.record.id,
                    &new_utterances,
                    state.scheduling.correction_pending_limit(),
                )
                .await
            {
                Ok(outcome) => {
                    for _ in 0..outcome.skipped {
                        state
                            .scheduling
                            .metrics
                            .record_skip(crate::scheduling::WorkClass::Correction, "capacity");
                    }
                    if outcome.skipped > 0 {
                        tracing::warn!(
                            skipped = outcome.skipped,
                            "rolling correction capacity full; skipped windows"
                        );
                    }
                }
                Err(error) => tracing::warn!(%error, "rolling correction trigger failed"),
            }
        }
        if let Some(pipeline) = pipeline {
            let wav = pcm16k_to_wav(&new_pcm).map_err(|error| error.to_string())?;
            let shadow_policy = policy_with_detected_language(&self.policy, language.as_deref());
            crate::model_pipeline::spawn_shadow_evaluation(
                state.store.clone(),
                pipeline,
                self.record.id.to_string(),
                Some(self.record.id),
                None,
                wav,
                "audio/wav".into(),
                shadow_policy,
                Some(crate::model_pipeline::ShadowEvaluationUsage {
                    store: state.store.clone(),
                    owner: self.owner,
                    session_id: Some(self.record.id),
                    user_ref: self.user_ref.clone(),
                    key_prefix: format!(
                        "live:{}:{}:{}:{end_samples}",
                        self.record.id.0, stream_id, channel_index
                    ),
                }),
            );
        }
        Ok(Some(LiveUpdate {
            stream_id,
            channel_index,
            transcript,
            new_pcm,
        }))
    }
}

fn policy_with_detected_language(
    base: &TranscribePolicy,
    language: Option<&str>,
) -> TranscribePolicy {
    let mut policy = base.clone();
    if policy.language.is_none() && !policy.has_expected_languages() {
        policy.language = language.map(str::to_owned);
    }
    policy
}

fn samples_to_ms(samples: u64) -> u64 {
    samples.saturating_mul(1000) / 16_000
}

struct LiveSpeechPlan {
    silence: bool,
    second_check: bool,
    skipped_ms: u64,
    disagreements: Vec<sap_domain::SpeechDisagreementRange>,
}

fn plan_live_speech(pcm: &[i16], config: &LoudnessConfig, base_ms: u64) -> LiveSpeechPlan {
    let duration_ms = samples_to_ms(pcm.len() as u64);
    match check_pcm_speech(pcm, config) {
        PcmSpeech::Silence if is_below_silence_floor(pcm) => LiveSpeechPlan {
            silence: true,
            second_check: false,
            skipped_ms: duration_ms,
            disagreements: Vec::new(),
        },
        // Quiet-room windows that earshot misses are forwarded unchanged, not dropped.
        PcmSpeech::Silence | PcmSpeech::Earshot => LiveSpeechPlan {
            silence: false,
            second_check: false,
            skipped_ms: 0,
            disagreements: Vec::new(),
        },
        PcmSpeech::SecondCheck(segments) => {
            let mut disagreements = Vec::new();
            for segment in segments {
                let start_ms = samples_to_ms((segment.start * 16_000.0).round().max(0.0) as u64)
                    .min(duration_ms);
                let end_ms = samples_to_ms((segment.end * 16_000.0).round().max(0.0) as u64)
                    .min(duration_ms);
                if end_ms > start_ms {
                    disagreements.push(sap_domain::SpeechDisagreementRange {
                        start_ms: base_ms.saturating_add(start_ms),
                        end_ms: base_ms.saturating_add(end_ms),
                    });
                }
            }
            LiveSpeechPlan {
                silence: false,
                second_check: true,
                skipped_ms: 0,
                disagreements,
            }
        }
    }
}

fn apply_live_window_metadata(
    transcript: &mut Transcript,
    plan: &LiveSpeechPlan,
    duration_ms: u64,
    elapsed_ms: Option<u64>,
    stock_dropped: bool,
) {
    if plan.silence {
        transcript.skipped_audio_ms = transcript.skipped_audio_ms.saturating_add(plan.skipped_ms);
        return;
    }
    if !plan.second_check {
        return;
    }
    for range in &plan.disagreements {
        if !transcript.speech_disagreements.contains(range) {
            transcript.speech_disagreements.push(*range);
        }
    }
    if let Some(elapsed) = elapsed_ms {
        transcript.second_check_model_ms = Some(
            transcript
                .second_check_model_ms
                .unwrap_or(0)
                .saturating_add(elapsed),
        );
    }
    if stock_dropped {
        transcript.skipped_audio_ms = transcript.skipped_audio_ms.saturating_add(duration_ms);
    } else {
        transcript.skipped_audio_ms = transcript.skipped_audio_ms.saturating_add(plan.skipped_ms);
    }
}

fn remaining_samples(samples: &[i16], processed_samples: u64) -> &[i16] {
    let skip = usize::try_from(processed_samples).unwrap_or(usize::MAX);
    if skip < samples.len() {
        &samples[skip..]
    } else {
        &[]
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

#[allow(clippy::too_many_arguments)]
async fn record_live_model_network(
    state: &AppState,
    owner: ResourceOwner,
    user_ref: Option<&str>,
    session_id: Uuid,
    transcriber: &dyn Transcriber,
    outbound_bytes: u64,
    inbound_bytes: u64,
    base_key: &str,
) {
    let identity = transcriber.model_identity();
    let url = ["base_url", "url", "endpoint"]
        .iter()
        .find_map(|key| identity.get(*key).and_then(Value::as_str))
        .map(str::to_owned);
    let class = url
        .as_deref()
        .map_or(sap_domain::NetworkClass::Internet, |url| {
            state.audio_stores.classifier().classify_url(url)
        });
    for (direction, bytes) in [
        (sap_domain::NetworkDirection::Out, outbound_bytes),
        (sap_domain::NetworkDirection::In, inbound_bytes),
    ] {
        crate::metering::record_network_quality(
            &state.store,
            owner,
            "model_call",
            direction,
            class,
            bytes,
            url.as_deref(),
            user_ref,
            None,
            Some(session_id),
            None,
            None,
            None,
            format!("{base_key}:{}", direction.as_str()),
            sap_domain::UsageQuality::Estimated,
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detected_language_is_not_synthesized_when_expected_languages_are_set() {
        let expected = TranscribePolicy {
            expected_languages: Some(vec!["he".into(), "en".into(), "es".into()]),
            ..TranscribePolicy::default()
        };
        let policy = policy_with_detected_language(&expected, Some("en"));
        assert_eq!(policy.language, None);
        assert_eq!(
            policy.effective_expected_languages(),
            Some(&["he".to_owned(), "en".to_owned(), "es".to_owned()][..])
        );

        let hinted = TranscribePolicy {
            language: Some("fr".into()),
            expected_languages: Some(vec!["en".into()]),
            ..TranscribePolicy::default()
        };
        assert_eq!(
            policy_with_detected_language(&hinted, Some("en"))
                .language
                .as_deref(),
            Some("fr")
        );

        let none = TranscribePolicy::default();
        assert_eq!(
            policy_with_detected_language(&none, Some("de"))
                .language
                .as_deref(),
            Some("de")
        );
    }

    #[tokio::test]
    async fn live_track_push_encoded_drains_more_than_30s_without_failing() {
        let compressed =
            include_bytes!("../../../crates/sap-processing/tests/fixtures/batch_tone.webm");
        let mut track = LiveTrack {
            spool_path: std::env::temp_dir().join("unused-live-track.webm"),
            spool_started_at: std::time::SystemTime::now(),
            spool_bytes: 0,
            spool: None,
            decoder: Some(StreamingAudioDecoder::new().unwrap()),
            pending_pcm: Vec::new(),
            processed_samples: 0,
            transcript: Transcript {
                language_evidence: None,
                status: TranscriptStatus::Provisional,
                language: None,
                languages: Vec::new(),
                utterances: Vec::new(),
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                invented_text_removed: Default::default(),
            },
            session: None,
            utterance: None,
            next_utterance_start_ms: 0,
            first_chunk_at: None,
            first_words_recorded: false,
            last_audited_removals: Default::default(),
            cache: None,
        };
        for chunk in compressed.chunks(2048) {
            track.push_encoded(chunk).await;
        }
        assert!(
            track.decoder.is_some(),
            "long live push must not disable the streaming decoder"
        );
        if let Some(decoder) = &mut track.decoder {
            decoder.end_input();
            while let Some(samples) = decoder.next_pcm().await.unwrap() {
                track.pending_pcm.extend(samples);
            }
        }
        assert!(
            track.pending_pcm.len() > 30 * 16_000,
            "live track drained {} PCM samples",
            track.pending_pcm.len()
        );
    }

    #[tokio::test]
    async fn restore_streams_more_than_30s_audio_without_fallback_or_offset_loss() {
        let compressed =
            include_bytes!("../../../crates/sap-processing/tests/fixtures/batch_tone.webm");
        let root = std::env::temp_dir().join(format!("sap-restore-long-{}", uuid::Uuid::new_v4()));
        let store = sap_audio_store::LocalAudioStore::new(&root);
        let mut keys = Vec::new();
        for (index, chunk) in compressed.chunks(2048).enumerate() {
            let key = format!("chunk-{index}.webm");
            let mut bytes = chunk;
            sap_audio_store::AudioStore::put(&store, &key, &mut bytes)
                .await
                .unwrap();
            keys.push(key);
        }
        let spool_path = root.join("restored.webm");
        let mut spool = tokio::fs::File::create(&spool_path).await.unwrap();
        let processed_samples = 1234_u64;
        let (decoder, mut pending_pcm, backfill) =
            restore_track_stream(Some(&store), &keys, &mut spool, processed_samples, Some(0))
                .await
                .unwrap();
        let mut decoder = decoder.expect(">30s compressed restore must not fall back");
        assert_eq!(backfill.len(), usize::try_from(processed_samples).unwrap());
        assert!(
            pending_pcm.len() > 30 * 16_000,
            "replayed audio must be ready before the session continues"
        );
        // The decoder is still open, so its last samples only appear once input ends.
        decoder.end_input();
        while let Some(samples) = decoder.next_pcm().await.unwrap() {
            pending_pcm.extend(samples);
        }

        let mut reference = StreamingAudioDecoder::new().unwrap();
        let mut expected = Vec::new();
        for chunk in compressed.chunks(2048) {
            reference.push_into(chunk, &mut expected).await.unwrap();
        }
        reference.end_input();
        while let Some(samples) = reference.next_pcm().await.unwrap() {
            expected.extend(samples);
        }
        assert_eq!(
            backfill,
            expected[..usize::try_from(processed_samples).unwrap()]
        );
        assert!(expected.len() > 30 * 16_000);
        let expected_len = expected.len() - usize::try_from(processed_samples).unwrap();
        assert_eq!(pending_pcm.len(), expected_len);
        drop(decoder);
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[test]
    fn remaining_samples_handles_more_than1000000_ms_without_cap() {
        // 1,000,000 ms is 16,000,000 samples; processed positions past it
        // must still skip the exact prefix rather than wrapping at the old cap.
        let samples = vec![0_i16; 16_000_010];
        let remaining = remaining_samples(&samples, 16_000_005);
        assert_eq!(remaining.len(), 5);
        assert!(remaining_samples(&samples, 16_000_010).is_empty());
        assert_eq!(samples_to_ms(16_000_005), 1_000_000);
        assert_eq!(samples_to_ms(16_000_010), 1_000_000);
        assert_eq!(samples_to_ms(32_000_000), 2_000_000);
    }
    fn noise_pcm(ms: usize, level_db: f32, seed: &mut u32) -> Vec<i16> {
        let rms = 10_f32.powf(level_db / 20.0);
        let scale = rms * 3_f32.sqrt() * 32_767.0;
        let mut out = Vec::with_capacity(ms * 16);
        for _ in 0..ms * 16 {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 17;
            *seed ^= *seed << 5;
            let unit = (*seed as f32 / u32::MAX as f32) * 2.0 - 1.0;
            out.push((unit * scale).round() as i16);
        }
        out
    }

    fn empty_transcript() -> Transcript {
        Transcript {
            language_evidence: None,
            invented_text_removed: Default::default(),
            status: TranscriptStatus::Provisional,
            language: None,
            languages: Vec::new(),
            utterances: Vec::new(),
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
        }
    }

    #[test]
    fn live_plan_skips_only_true_silence_and_forwards_quiet_rooms() {
        let config = LoudnessConfig::default();
        let silent = vec![0_i16; 8_000];
        let plan = plan_live_speech(&silent, &config, 0);
        assert!(plan.silence);
        assert_eq!(plan.skipped_ms, 500);

        let mut seed = 7;
        let quiet = noise_pcm(500, -62.0, &mut seed);
        let plan = plan_live_speech(&quiet, &config, 0);
        assert!(!plan.silence);
        assert!(!plan.second_check);
        assert_eq!(plan.skipped_ms, 0);
    }

    #[test]
    fn live_plan_marks_second_check_disagreements() {
        let config = LoudnessConfig::default();
        let mut seed = 11;
        let mut pcm = noise_pcm(600, -35.0, &mut seed);
        pcm.extend(noise_pcm(400, -30.0, &mut seed));
        pcm.extend(noise_pcm(600, -35.0, &mut seed));
        let plan = plan_live_speech(&pcm, &config, 1_000);
        assert!(!plan.silence);
        assert!(plan.second_check);
        assert_eq!(plan.disagreements.len(), 1);
        assert!(plan.disagreements[0].start_ms >= 1_400);
        assert_eq!(plan.skipped_ms, 0);
    }

    #[test]
    fn live_failure_retry_does_not_duplicate_metadata() {
        let config = LoudnessConfig::default();
        let mut seed = 13;
        let mut pcm = noise_pcm(600, -35.0, &mut seed);
        pcm.extend(noise_pcm(400, -30.0, &mut seed));
        pcm.extend(noise_pcm(600, -35.0, &mut seed));
        let plan = plan_live_speech(&pcm, &config, 0);
        let mut transcript = empty_transcript();
        // First attempt fails before metadata is applied.
        assert!(transcript.speech_disagreements.is_empty());
        assert_eq!(transcript.second_check_model_ms, None);
        // Retry succeeds and applies metadata once; repeating it stays idempotent.
        apply_live_window_metadata(&mut transcript, &plan, 1_600, Some(5), false);
        apply_live_window_metadata(&mut transcript, &plan, 1_600, None, false);
        assert_eq!(transcript.speech_disagreements.len(), 1);
        assert_eq!(transcript.second_check_model_ms, Some(5));
        assert_eq!(transcript.skipped_audio_ms, 0);
    }

    #[test]
    fn live_stream_final_event_sets_utterance_language_metadata() {
        let mut track = LiveTrack {
            last_audited_removals: Default::default(),
            cache: None,
            spool_path: std::path::PathBuf::new(),
            spool_started_at: std::time::SystemTime::now(),
            spool_bytes: 0,
            spool: None,
            decoder: None,
            pending_pcm: Vec::new(),
            processed_samples: 0,
            transcript: Transcript {
                language_evidence: None,
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                status: TranscriptStatus::Provisional,
                language: None,
                utterances: Vec::new(),
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                languages: Vec::new(),
            },
            session: None,
            utterance: None,
            next_utterance_start_ms: 0,
            first_chunk_at: None,
            first_words_recorded: false,
        };
        let completed = track.apply_events(
            vec![
                sap_processing::StreamEvent::Partial { text: "bon".into() },
                sap_processing::StreamEvent::Final {
                    text: "bonjour".into(),
                    language: Some("fr".into()),
                },
                sap_processing::StreamEvent::TurnEnd,
            ],
            1_000,
        );
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].language.as_deref(), Some("fr"));
        assert_eq!(
            completed[0].language_source,
            Some(sap_domain::LanguageSource::Detected)
        );
        assert_eq!(completed[0].language_confidence, Some(1.0));
        assert_eq!(track.transcript.language.as_deref(), Some("fr"));
        assert_eq!(track.transcript.languages, vec!["fr".to_owned()]);
    }
    #[test]
    fn live_stream_filter_removes_credit_and_prompt_echo_and_honors_off_switch() {
        let mut track = LiveTrack {
            last_audited_removals: Default::default(),
            cache: None,
            spool_path: std::path::PathBuf::new(),
            spool_started_at: std::time::SystemTime::now(),
            spool_bytes: 0,
            spool: None,
            decoder: None,
            pending_pcm: Vec::new(),
            processed_samples: 0,
            transcript: empty_transcript(),
            session: None,
            utterance: None,
            next_utterance_start_ms: 0,
            first_chunk_at: None,
            first_words_recorded: false,
        };
        let mut completed = track.apply_events(
            vec![
                sap_processing::StreamEvent::Final {
                    text: "Hello. Subtitles by the Amara.org community".into(),
                    language: Some("en".into()),
                },
                sap_processing::StreamEvent::TurnEnd,
            ],
            500,
        );
        assert_eq!(completed.len(), 1);
        filter_live_transcript_and_completed(
            &mut track.transcript,
            &mut completed,
            None,
            true,
            false,
        );
        assert_eq!(track.transcript.utterances[0].text, "Hello.");
        assert_eq!(completed[0].text, "Hello.");
        assert!(
            completed[0]
                .flag_reasons
                .contains(&sap_domain::FlagReason::SubtitleCredit)
        );
        assert_eq!(track.transcript.invented_text_removed.subtitle_credit, 1);
        assert!(
            track.transcript.utterances[0]
                .flag_reasons
                .contains(&sap_domain::FlagReason::SubtitleCredit)
        );

        let mut completed = track.apply_events(
            vec![
                sap_processing::StreamEvent::Final {
                    text: "alpha alpha".into(),
                    language: Some("en".into()),
                },
                sap_processing::StreamEvent::TurnEnd,
            ],
            1_000,
        );
        assert_eq!(completed.len(), 1);
        let keyterms = vec![sap_domain::KeytermEntry::Plain("alpha".into())];
        filter_live_transcript_and_completed(
            &mut track.transcript,
            &mut completed,
            Some(&keyterms),
            true,
            false,
        );
        assert!(track.transcript.utterances[1].text.is_empty());
        assert!(completed[0].text.is_empty());
        assert!(
            completed[0]
                .flag_reasons
                .contains(&sap_domain::FlagReason::PromptEcho)
        );
        assert_eq!(track.transcript.invented_text_removed.prompt_echo, 1);
        assert!(
            track.transcript.utterances[1]
                .flag_reasons
                .contains(&sap_domain::FlagReason::PromptEcho)
        );

        let disabled = empty_transcript();
        let mut disabled_track = LiveTrack {
            last_audited_removals: Default::default(),
            cache: None,
            spool_path: std::path::PathBuf::new(),
            spool_started_at: std::time::SystemTime::now(),
            spool_bytes: 0,
            spool: None,
            decoder: None,
            pending_pcm: Vec::new(),
            processed_samples: 0,
            transcript: disabled,
            session: None,
            utterance: None,
            next_utterance_start_ms: 0,
            first_chunk_at: None,
            first_words_recorded: false,
        };
        disabled_track.apply_events(
            vec![
                sap_processing::StreamEvent::Final {
                    text: "Hello. Subtitles by the Amara.org community".into(),
                    language: Some("en".into()),
                },
                sap_processing::StreamEvent::TurnEnd,
            ],
            500,
        );
        filter_live_transcript(&mut disabled_track.transcript, None, false, false);
        assert_eq!(
            disabled_track.transcript.utterances[0].text,
            "Hello. Subtitles by the Amara.org community"
        );
        assert!(disabled_track.transcript.invented_text_removed.is_empty());
    }
}
