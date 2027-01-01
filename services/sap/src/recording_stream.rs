//! Upload and durable event WebSocket handling for recordings and sessions.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::forward::LiveSocket as _;
use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use sap_domain::{
    DraftAnnotation, DraftMode, RecordingId, RecordingSource, ResourceKind, ResourceOwner,
    SessionId, SessionStatus,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{Action, AuthCaller};
use crate::recordings::{finalize_recording, snapshot};
use crate::scheduling::{LivePermit, WorkClass};
use crate::session::{LiveSession, send, validate_draft};
use crate::upload::parse_chunk;

#[derive(Debug, Deserialize, Default, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct StreamQuery {
    #[serde(default)]
    pub after: Option<i64>,
    #[serde(default)]
    pub ticket: Option<String>,
}

pub(crate) fn admit_server_live(
    state: &AppState,
    source: RecordingSource,
    draft_mode: DraftMode,
) -> Result<Option<LivePermit>, ApiError> {
    if source != RecordingSource::Live || draft_mode != DraftMode::Server {
        return Ok(None);
    }
    if !state.scheduling.live_enabled() {
        return Err(ApiError::Unavailable(
            "live transcription is not enabled on this server".into(),
        ));
    }
    Ok(Some(state.scheduling.try_acquire_live().map_err(
        |error| ApiError::Unavailable(error.to_string()),
    )?))
}

#[utoipa::path(
    get,
    path = "/v1/recordings/{recording_id}/stream",
    operation_id = "streamRecordingInput",
    tag = "recordings",
    summary = "Stream recording input over WebSocket",
    params(("recording_id" = Uuid, Path), StreamQuery),
    responses((status = 101, description = "WebSocket upgrade")),
    extensions(("x-websocket" = json!(true)))
)]
pub(crate) async fn attach_recording_stream(
    State(state): State<AppState>,
    caller: Option<AuthCaller>,
    Path(id): Path<Uuid>,
    Query(query): Query<StreamQuery>,
    headers: axum::http::HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let caller = match caller {
        Some(AuthCaller(caller)) => caller,
        None => {
            let ticket = query.ticket.as_deref().ok_or(ApiError::Unauthorized)?;
            let origin = headers
                .get(axum::http::header::ORIGIN)
                .and_then(|value| value.to_str().ok());
            state
                .auth
                .authenticate_ticket(ticket, ResourceKind::Recording, id, "stream", origin)
                .await?
        }
    };
    let owner = caller.owner()?;
    let Some(record) = state.store.get_recording(owner, RecordingId(id)).await? else {
        return Err(ApiError::NotFound("recording not found".into()));
    };
    caller.require_resource(
        match record.source {
            RecordingSource::Live => Action::LiveUse,
            RecordingSource::Upload => Action::AudioWrite,
        },
        ResourceKind::Recording,
        id,
    )?;
    let session = state
        .store
        .get_session(owner, record.session_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("session not found".into()))?;
    let forward_owner = if record.source == RecordingSource::Live {
        crate::session::cluster_session_owner(&state, session.id).await?
    } else {
        None
    };
    let requirements = state
        .compliance
        .requirements_for_policy(&session.policy)
        .await;
    if forward_owner.is_some() {
        state
            .compliance
            .check_profiles(&requirements)
            .map_err(|error| ApiError::Unavailable(error.to_string()))?;
    } else {
        crate::compliance::validate_backends(&state, Some(owner.tenant_id), &requirements).await?;
    }
    let live_permit = if forward_owner.is_none() {
        admit_server_live(&state, record.source, session.draft_mode)?
    } else {
        None
    };
    let expires_at = caller
        .grant()
        .map(|grant| tokio::time::Instant::now() + grant.expires_in);
    let user_ref = caller.user_ref().map(str::to_owned);
    let reservation = crate::quotas::Reservation::create(
        &state,
        owner,
        user_ref.as_deref(),
        "ws_connections",
        1,
        86_400,
    )
    .await?;
    let after = query.after.unwrap_or(0);
    let ws_guard = sap_telemetry::GaugeGuard::increment(
        sap_telemetry::global(),
        sap_telemetry::spec::SAP_API_WEBSOCKETS_OPEN,
        &[("sap.websocket.operation", "recording")],
    );
    if let Some(owner_node) = forward_owner {
        let connection = crate::forward::open_forward_stream(
            &state,
            &owner_node,
            crate::forward::ForwardStreamOptions {
                kind: sap_cluster::ForwardKind::RecordingStream,
                owner,
                resource_id: id,
                after,
                expires_at,
                user_ref,
            },
        )
        .await?;
        return Ok(upgrade
            .on_upgrade(move |socket| async move {
                let _guard = ws_guard;
                let _reservation = reservation;
                crate::forward::bridge_websocket(socket, connection).await;
            })
            .into_response());
    }
    Ok(upgrade
        .on_upgrade(move |socket| async move {
            let _guard = ws_guard;
            let _reservation = reservation;
            let mut socket = socket;
            serve_stream(
                &mut socket,
                state,
                owner,
                user_ref,
                record,
                after,
                expires_at,
                live_permit,
            )
            .await;
        })
        .into_response())
}

pub(crate) async fn attach_session_stream(
    State(state): State<AppState>,
    owner: ResourceOwner,
    Path(id): Path<Uuid>,
    Query(query): Query<StreamQuery>,
    upgrade: WebSocketUpgrade,
    expires_at: Option<tokio::time::Instant>,
    user_ref: Option<String>,
) -> Result<Response, ApiError> {
    let session_id = SessionId(id);
    let Some(session) = state.store.get_session(owner, session_id).await? else {
        return Err(ApiError::NotFound("session not found".into()));
    };
    let recording_id = state
        .store
        .ensure_recording(owner, session_id, RecordingSource::Live)
        .await?;
    let Some(record) = state.store.get_recording(owner, recording_id).await? else {
        return Err(ApiError::Internal("recording disappeared".into()));
    };
    let after = query.after.unwrap_or(0);
    let requirements = state
        .compliance
        .requirements_for_policy(&session.policy)
        .await;
    let forward_owner = crate::session::cluster_session_owner(&state, session_id).await?;
    if forward_owner.is_some() {
        state
            .compliance
            .check_profiles(&requirements)
            .map_err(|error| ApiError::Unavailable(error.to_string()))?;
    } else {
        crate::compliance::validate_backends(&state, Some(owner.tenant_id), &requirements).await?;
    }
    let live_permit = if forward_owner.is_none() {
        admit_server_live(&state, RecordingSource::Live, session.draft_mode)?
    } else {
        None
    };
    let reservation = crate::quotas::Reservation::create(
        &state,
        owner,
        user_ref.as_deref(),
        "ws_connections",
        1,
        86_400,
    )
    .await?;
    let ws_guard = sap_telemetry::GaugeGuard::increment(
        sap_telemetry::global(),
        sap_telemetry::spec::SAP_API_WEBSOCKETS_OPEN,
        &[("sap.websocket.operation", "live")],
    );
    if let Some(owner_node) = forward_owner {
        let connection = crate::forward::open_forward_stream(
            &state,
            &owner_node,
            crate::forward::ForwardStreamOptions {
                kind: sap_cluster::ForwardKind::SessionStream,
                owner,
                resource_id: id,
                after,
                expires_at,
                user_ref,
            },
        )
        .await?;
        return Ok(upgrade
            .on_upgrade(move |socket| async move {
                let _guard = ws_guard;
                let _reservation = reservation;
                crate::forward::bridge_websocket(socket, connection).await;
            })
            .into_response());
    }
    Ok(upgrade
        .on_upgrade(move |socket| async move {
            let _guard = ws_guard;
            let _reservation = reservation;
            let mut socket = socket;
            serve_stream(
                &mut socket,
                state,
                owner,
                user_ref,
                record,
                after,
                expires_at,
                live_permit,
            )
            .await;
        })
        .into_response())
}

#[utoipa::path(
    get,
    path = "/v1/recordings/{recording_id}/events/stream",
    operation_id = "streamRecordingEvents",
    tag = "recordings",
    summary = "Stream recording events over WebSocket",
    params(("recording_id" = Uuid, Path), StreamQuery),
    responses((status = 101, description = "WebSocket upgrade")),
    extensions(("x-websocket" = json!(true)))
)]
pub(crate) async fn attach_events_stream(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(id): Path<Uuid>,
    Query(query): Query<StreamQuery>,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    caller.require_resource(Action::JobsRead, ResourceKind::Recording, id)?;
    let owner = caller.owner()?;
    let Some(record) = state.store.get_recording(owner, RecordingId(id)).await? else {
        return Err(ApiError::NotFound("recording not found".into()));
    };
    let after = query.after.unwrap_or(0);
    let ws_guard = sap_telemetry::GaugeGuard::increment(
        sap_telemetry::global(),
        sap_telemetry::spec::SAP_API_WEBSOCKETS_OPEN,
        &[("sap.websocket.operation", "events")],
    );
    Ok(upgrade
        .on_upgrade(move |socket| {
            let _guard = ws_guard;
            serve_events(socket, state, owner, record, after)
        })
        .into_response())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn serve_stream<S: crate::forward::LiveSocket>(
    socket: &mut S,
    state: AppState,
    owner: ResourceOwner,
    user_ref: Option<String>,
    record: sap_store::RecordingRecord,
    after: i64,
    expires_at: Option<tokio::time::Instant>,
    live_permit: Option<LivePermit>,
) {
    let Some(mut session) = state
        .store
        .get_session(owner, record.session_id)
        .await
        .ok()
        .flatten()
    else {
        let _ = send(
            socket,
            json!({"type": "error", "code": "not_found", "message": "session not found"}),
        )
        .await;
        return;
    };
    let mut metered = crate::metering::MeteredSocket::new(
        socket,
        state.store.clone(),
        owner,
        user_ref.clone(),
        Some(session.id.0),
        Some(record.id.0),
        state.audio_stores.classifier().client_class,
    );
    let socket = &mut metered;
    let existing_chunks = state
        .store
        .list_session_chunks(owner, session.id)
        .await
        .map(|chunks| !chunks.is_empty())
        .unwrap_or(false);
    if existing_chunks || after > 0 {
        sap_telemetry::increment_counter(
            sap_telemetry::spec::SAP_LIVE_RECONNECTS,
            &[("sap.websocket.operation", "recording")],
        );
    }
    let mut live_permit = live_permit;
    let mut live = if record.source == RecordingSource::Live
        && session.draft_mode == DraftMode::Server
        && live_permit.is_some()
    {
        match LiveSession::new(&state, owner, session.clone()).await {
            Ok(live) => Some(live),
            Err(error) => {
                let _ = send(
                    socket,
                    json!({
                        "type": "error",
                        "code": "compliance_denied",
                        "message": error,
                        "fatal": true
                    }),
                )
                .await;
                return;
            }
        }
    } else {
        None
    };
    let mut last_live: HashMap<(u16, u16), Instant> = HashMap::new();
    let mut cursor = after;
    if let Ok(events) = state
        .store
        .list_recording_events(owner, record.id, after, 500)
        .await
    {
        for event in events {
            cursor = cursor.max(event.id);
            let _ = send(
                socket,
                json!({"type": "event", "id": event.id, "event_type": event.event_type, "data": event.payload}),
            )
            .await;
        }
    }
    match snapshot(&state, owner, &record).await {
        Ok(snapshot) => {
            if let Some(value) = snapshot["event_cursor"].as_i64() {
                cursor = cursor.max(value);
            }
            let _ = send(socket, json!({"type": "snapshot", "recording": snapshot})).await;
        }
        Err(error) => {
            let _ = send(
                socket,
                json!({"type": "error", "code": "snapshot_failed", "message": format!("{error:?}")}),
            )
            .await;
            return;
        }
    }

    let mut tick = tokio::time::interval(Duration::from_millis(300));
    let mut shutdown = state.shutdown.subscribe();
    let mut reconnecting = false;
    'stream: loop {
        let message = tokio::select! {
            biased;
            () = crate::shutdown::wait_for_drain(&mut shutdown) => {
                reconnecting = true;
                break 'stream;
            }
            result = async {
                match expires_at {
                    Some(deadline) => tokio::time::timeout_at(deadline, socket.recv())
                        .await
                        .map_err(|_| ()),
                    None => Ok(socket.recv().await),
                }
            } => match result {
                Ok(Some(Ok(message))) => message,
                Ok(_) => break,
                Err(()) => {
                    let _ = send(
                        socket,
                        json!({"type": "error", "code": "credential_expired", "fatal": true}),
                    )
                    .await;
                    break;
                }
            },
            _ = tick.tick() => {
                match state.store.tenant_is_active(owner.tenant_id).await {
                    Ok(true) => {}
                    Ok(false) => {
                        crate::session::close_for_inactive_tenant(socket).await;
                        break;
                    }
                    Err(_) => continue,
                }
                if let Ok(Some(reset_at)) = state.store.spend_limit_reached(owner.tenant_id).await {
                    let _ = finalize_recording(&state, owner, &record, None).await;
                    crate::session::warn_spend_limit_and_close(socket, &reset_at).await;
                    break;
                }
                match state.store.get_recording(owner, record.id).await {
                    Ok(Some(_)) => {}
                    Ok(None) => {
                        let _ = send(socket, json!({"type": "deleted"})).await;
                        break;
                    }
                    Err(_) => continue,
                }
                if let Ok(events) = state
                    .store
                    .list_recording_events(owner, record.id, cursor, 100)
                    .await
                {
                    for event in events {
                        cursor = cursor.max(event.id);
                        if send(
                            socket,
                            json!({"type": "event", "id": event.id, "event_type": event.event_type, "data": event.payload}),
                        )
                        .await
                        .is_err()
                        {
                            return;
                        }
                    }
                }
                continue;
            }
        };
        match message {
            Message::Binary(bytes) => {
                let received = Instant::now();
                if session.status != SessionStatus::Open {
                    let _ = send(
                        socket,
                        json!({"type": "error", "code": "closed", "message": "session is closed", "fatal": true}),
                    )
                    .await;
                    break;
                }
                let parsed = match parse_chunk(&bytes) {
                    Ok(chunk) => chunk,
                    Err(error) => {
                        let _ = send(
                            socket,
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
                match crate::upload::store_chunk_inner(
                    &state,
                    owner,
                    user_ref.as_deref(),
                    session.id,
                    &parsed,
                    false,
                )
                .await
                {
                    Ok(ack) => {
                        let _ = send(socket, ack).await;
                        let track_key = (parsed.stream_id, parsed.channel_index);
                        if let Some(live) = &mut live
                            && let Err(error) = live
                                .push_chunk(parsed.stream_id, parsed.channel_index, parsed.payload)
                                .await
                        {
                            tracing::debug!(%error, "live audio buffering deferred");
                        }
                        let streaming = state
                            .live_transcriber
                            .as_ref()
                            .is_some_and(|transcriber| transcriber.supports_streaming());
                        let due = streaming
                            || last_live.get(&track_key).is_none_or(|instant| {
                                instant.elapsed() >= Duration::from_millis(500)
                            });
                        if due && let Some(live) = &mut live {
                            state
                                .scheduling
                                .metrics
                                .record_wait(WorkClass::Live, received.elapsed());
                            let _run = state.scheduling.metrics.start_run(WorkClass::Live);
                            match live
                                .publish_track(&state, parsed.stream_id, parsed.channel_index)
                                .await
                            {
                                Ok(Some(update)) => {
                                    last_live.insert(track_key, Instant::now());
                                    let _ = send(
                                        socket,
                                        json!({
                                            "type": "transcript",
                                            "stream_id": update.stream_id,
                                            "channel_index": update.channel_index,
                                            "transcript": update.transcript,
                                        }),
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
                            socket,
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
                    match handle_draft(&state, owner, &session, &draft).await {
                        Ok(applied) => {
                            if applied {
                                let _ = state
                                    .store
                                    .append_session_recording_event(
                                        owner,
                                        session.id,
                                        "draft",
                                        &serde_json::to_value(&draft).unwrap_or(Value::Null),
                                    )
                                    .await;
                            }
                            let _ = send(
                                socket,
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
                                socket,
                                json!({"type": "error", "code": "invalid_draft", "message": error}),
                            )
                            .await;
                        }
                    }
                }
                Ok(ClientMessage::Close { checksum_sha256 })
                | Ok(ClientMessage::Finalize { checksum_sha256 }) => {
                    match finalize_recording(&state, owner, &record, checksum_sha256.as_deref())
                        .await
                    {
                        Ok(_) => {
                            let _ = send(socket, json!({"type": "closed"})).await;
                            break;
                        }
                        Err(error) => {
                            let _ = send(
                                socket,
                                json!({"type": "error", "code": "finalize_failed", "message": error.to_string()}),
                            )
                            .await;
                        }
                    }
                }
                Ok(ClientMessage::ServerTranscription) => {
                    if live.is_none()
                        && session.draft_mode == DraftMode::Client
                        && record.source == RecordingSource::Live
                    {
                        if !state.scheduling.live_enabled() {
                            let _ = send(
                                socket,
                                json!({
                                    "type": "error",
                                    "code": "live_unavailable",
                                    "message": "live transcription is not enabled on this server"
                                }),
                            )
                            .await;
                        } else {
                            match state.scheduling.try_acquire_live() {
                                Ok(permit) => {
                                    match LiveSession::new(&state, owner, session.clone()).await {
                                        Ok(live_session) => {
                                            live_permit = Some(permit);
                                            let _ = state
                                                .store
                                                .append_session_recording_event(
                                                    owner,
                                                    session.id,
                                                    "transcription_source",
                                                    &json!({"source": "server"}),
                                                )
                                                .await;
                                            live = Some(live_session);
                                        }
                                        Err(error) => {
                                            let _ = send(
                                                socket,
                                                json!({
                                                    "type": "error",
                                                    "code": "compliance_denied",
                                                    "message": error
                                                }),
                                            )
                                            .await;
                                        }
                                    }
                                }
                                Err(error) => {
                                    let _ = send(
                                        socket,
                                        json!({
                                            "type": "error",
                                            "code": "capacity_full",
                                            "message": error.to_string()
                                        }),
                                    )
                                    .await;
                                }
                            }
                        }
                    }
                    let _ = send(
                        socket,
                        json!({
                            "type": "transcription_source",
                            "source": if live.is_some() { "server" } else { "unavailable" },
                        }),
                    )
                    .await;
                }
                Err(error) => {
                    let _ = send(
                        socket,
                        json!({"type": "error", "code": "invalid_message", "message": format!("invalid message: {error}")}),
                    )
                    .await;
                }
            },
            Message::Close(_) => break,
            _ => {}
        }
        if let Ok(Some(updated)) = state.store.get_session(owner, session.id).await {
            session = updated;
        }
    }
    if reconnecting {
        crate::session::send_reconnect(socket).await;
    }
    drop(live_permit);
}

async fn handle_draft(
    state: &AppState,
    owner: ResourceOwner,
    session: &sap_store::SessionRecord,
    draft: &DraftAnnotation,
) -> Result<bool, String> {
    validate_draft(state, owner, session, draft).await?;
    state
        .store
        .upsert_draft(owner, session.id, draft)
        .await
        .map_err(|error| error.to_string())
}

async fn serve_events<S: crate::forward::LiveSocket>(
    mut socket: S,
    state: AppState,
    owner: ResourceOwner,
    record: sap_store::RecordingRecord,
    after: i64,
) {
    let mut metered = crate::metering::MeteredSocket::new(
        &mut socket,
        state.store.clone(),
        owner,
        None,
        Some(record.session_id.0),
        Some(record.id.0),
        state.audio_stores.classifier().client_class,
    );
    let socket = &mut metered;
    let mut cursor = after;
    if let Ok(events) = state
        .store
        .list_recording_events(owner, record.id, after, 500)
        .await
    {
        for event in events {
            cursor = cursor.max(event.id);
            let _ = send(
                socket,
                json!({"type": "event", "id": event.id, "event_type": event.event_type, "data": event.payload}),
            )
            .await;
        }
    }
    match snapshot(&state, owner, &record).await {
        Ok(snapshot) => {
            if let Some(value) = snapshot["event_cursor"].as_i64() {
                cursor = cursor.max(value);
            }
            let _ = send(socket, json!({"type": "snapshot", "recording": snapshot})).await;
        }
        Err(_) => return,
    }
    let mut tick = tokio::time::interval(Duration::from_millis(300));
    let mut shutdown = state.shutdown.subscribe();
    let mut reconnecting = false;
    loop {
        tokio::select! {
            biased;
            () = crate::shutdown::wait_for_drain(&mut shutdown) => {
                reconnecting = true;
                break;
            }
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
                match state.store.tenant_is_active(owner.tenant_id).await {
                    Ok(true) => {}
                    Ok(false) => {
                        crate::session::close_for_inactive_tenant(socket).await;
                        break;
                    }
                    Err(_) => continue,
                }
                match state.store.get_recording(owner, record.id).await {
                    Ok(Some(_)) => {}
                    Ok(None) => {
                        let _ = send(socket, json!({"type": "deleted"})).await;
                        break;
                    }
                    Err(_) => continue,
                }
                if let Ok(events) = state.store.list_recording_events(owner, record.id, cursor, 100).await {
                    for event in events {
                        cursor = cursor.max(event.id);
                        if send(
                            socket,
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
    if reconnecting {
        crate::session::send_reconnect(socket).await;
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
