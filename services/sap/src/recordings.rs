//! App-facing recordings API composed from sessions, audio, jobs, and transcripts.

use std::collections::{BTreeMap, BTreeSet};

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use sap_domain::{
    DraftMode, JobId, RecordingId, RecordingPartStatus, RecordingSource, ResourceKind,
    ResourceOwner, SessionId, SessionStatus, TrackRelationship, derive_recording_status,
    validate_track_relationships,
};
use sap_store::{RecordingRecord, SessionRecord};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{Action, AuthCaller};
use crate::upload::{parse_chunk, store_chunk};

/// Creates a recording and its internal input session.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateRecording {
    #[schema(inline)]
    source: RecordingSource,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    #[schema(nullable = false)]
    destination: Option<String>,
    #[serde(default)]
    #[schema(nullable = false)]
    media_type: Option<String>,
    #[serde(default)]
    #[schema(value_type = crate::wire::TranscribePolicy)]
    policy: Value,
    #[serde(default)]
    #[schema(value_type = Option<crate::wire::RollingCorrectionConfig>)]
    rolling_correction: Option<Value>,
    #[serde(default)]
    #[schema(inline, nullable = false)]
    draft_mode: Option<DraftMode>,
    #[serde(default)]
    #[schema(inline)]
    track_relationships: Vec<TrackRelationship>,
    #[serde(default)]
    #[schema(minimum = 0)]
    expected_size_bytes: Option<i64>,
    #[serde(default)]
    #[schema(pattern = "^[0-9a-fA-F]{64}$")]
    checksum_sha256: Option<String>,
    #[serde(default)]
    grant: Option<crate::grants::NewGrant>,
}

#[utoipa::path(
    post,
    path = "/v1/recordings",
    operation_id = "createRecording",
    tag = "recordings",
    summary = "Create a recording",
    params(crate::wire::IdempotencyKeyHeader),
    request_body = CreateRecording,
    responses((status = 200, description = "Successful response", body = crate::wire::CreatedRecording))
)]
pub(crate) async fn create_recording(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let key = crate::idempotency::key(&headers)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let fingerprint = crate::idempotency::fingerprint(&body);
    let owner = caller.owner()?;
    crate::idempotency::precheck(
        &state.store,
        owner,
        "recordings.create",
        key.as_deref(),
        &fingerprint,
    )
    .await?;
    let request: CreateRecording = crate::idempotency::parse_json(&headers, &body)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    validate_track_relationships(&request.track_relationships).map_err(ApiError::BadRequest)?;
    caller.require(match request.source {
        RecordingSource::Upload => Action::AudioWrite,
        RecordingSource::Live => Action::LiveUse,
    })?;
    if request.source == RecordingSource::Live
        && state.scheduling.live_enabled()
        && !state.scheduling.live_available()
    {
        state.scheduling.record_live_capacity_refusal();
        return Err(ApiError::Unavailable("live capacity is full".into()));
    }
    if request.source == RecordingSource::Upload && request.expected_size_bytes.is_none() {
        return Err(ApiError::BadRequest(
            "upload recordings must declare expected_size_bytes".into(),
        ));
    }
    if let Some(size) = request.expected_size_bytes
        && size < 0
    {
        return Err(ApiError::BadRequest(
            "expected_size_bytes must be non-negative".into(),
        ));
    }
    if let Some(checksum) = &request.checksum_sha256
        && !is_sha256_hex(checksum)
    {
        return Err(ApiError::BadRequest(
            "checksum_sha256 must be a 64-character hex digest".into(),
        ));
    }
    let destination = request
        .destination
        .clone()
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
    let media_type = request
        .media_type
        .clone()
        .unwrap_or_else(|| "audio/webm".to_owned());
    let mut policy = crate::rolling::normalize_policy(
        request.policy.clone(),
        request.rolling_correction.clone(),
    )
    .map_err(ApiError::BadRequest)?;
    sap_processing::normalize_policy_json(&mut policy).map_err(ApiError::BadRequest)?;
    let requirements = crate::compliance::resolve_policy(&state, &caller, &mut policy).await?;
    crate::speaker_sources::validate_policy(&state, owner, &mut policy, &requirements).await?;
    crate::compliance::validate_backends(&state, caller.tenant_id, &requirements).await?;
    let draft_mode = request.draft_mode.unwrap_or(match request.source {
        RecordingSource::Live => DraftMode::Server,
        RecordingSource::Upload => DraftMode::Server,
    });
    let prepared_grant = request
        .grant
        .as_ref()
        .map(|request_grant| {
            crate::grants::prepare_recording_grant(&caller, request.source, request_grant)
        })
        .transpose()?;
    let grant_user_ref = prepared_grant
        .as_ref()
        .map(|grant| grant.user_ref().to_owned())
        .or_else(|| caller.user_ref().map(str::to_owned));
    let mut audit_records = crate::audit::plan_session_audit(
        &state,
        &requirements,
        &policy,
        grant_user_ref.clone(),
        None,
        None,
    )
    .await?;
    let expected_live_cost = if request.source == RecordingSource::Live {
        crate::spend::expected_live_cost(&state, owner.tenant_id).await
    } else {
        rust_decimal::Decimal::ZERO
    };
    let Some(key) = key else {
        let live_reservation = if request.source == RecordingSource::Live {
            Some(
                crate::quotas::Reservation::create_with_cost(
                    &state,
                    owner,
                    grant_user_ref.as_deref(),
                    "concurrent_live_sessions",
                    1,
                    86_400,
                    expected_live_cost,
                )
                .await?,
            )
        } else {
            None
        };
        let session_id = match state
            .store
            .create_session_with_relationships(
                owner,
                &destination,
                draft_mode,
                &media_type,
                policy,
                &request.track_relationships,
            )
            .await
        {
            Ok(session_id) => session_id,
            Err(error) => return Err(error.into()),
        };
        for record in &mut audit_records {
            record.session_id = Some(session_id);
        }
        if let Err(error) = crate::audit::append_session_audit(&state, owner, &audit_records).await
        {
            delete_session_and_objects(&state, owner, session_id).await;
            return Err(error);
        }
        if let Some(reservation) = live_reservation {
            if let Err(error) = state
                .store
                .set_session_quota_reservation(owner, session_id, reservation.id())
                .await
            {
                delete_session_and_objects(&state, owner, session_id).await;
                return Err(error.into());
            }
            let _ = reservation.disarm();
        }
        if let Some(user_ref) = grant_user_ref.as_deref()
            && let Err(error) = state
                .store
                .set_session_user_ref(owner, session_id, user_ref)
                .await
        {
            delete_session_and_objects(&state, owner, session_id).await;
            return Err(error.into());
        }
        let recording_id = match state
            .store
            .create_recording(
                owner,
                session_id,
                request.source,
                request.title.as_deref(),
                request.expected_size_bytes,
                request.checksum_sha256.as_deref(),
            )
            .await
        {
            Ok(recording_id) => recording_id,
            Err(error) => {
                delete_session_and_objects(&state, owner, session_id).await;
                return Err(error.into());
            }
        };
        let record = state
            .store
            .get_recording(owner, recording_id)
            .await?
            .ok_or_else(|| ApiError::Internal("recording disappeared".into()))?;
        let mut body = snapshot(&state, owner, &record).await?;
        if let (Some(prepared), Some(request_grant)) = (prepared_grant, &request.grant) {
            match crate::grants::insert_recording_grant(&state, prepared, recording_id).await {
                Ok((grant_id, token)) => {
                    body["grant"] = json!({
                        "id": grant_id,
                        "token": token,
                        "user_ref": request_grant.user_ref,
                    });
                }
                Err(error) => {
                    let _ = state.store.delete_recording(owner, recording_id).await;
                    return Err(error);
                }
            }
        }
        return Ok(Json(body).into_response());
    };

    let session_id = SessionId::new();
    let recording_id = RecordingId::new();
    let source = request.source;
    let title = request.title;
    let expected_size_bytes = request.expected_size_bytes;
    let checksum_sha256 = request.checksum_sha256;
    let track_relationships = request.track_relationships;
    let live_reservation_id = (source == RecordingSource::Live).then(Uuid::now_v7);
    for record in &mut audit_records {
        record.session_id = Some(session_id);
    }
    let sinks = state.audit.sink_names();
    let result = state
        .store
        .idempotent(owner, "recordings.create", &key, &fingerprint, |tx| {
            let destination = destination.clone();
            let media_type = media_type.clone();
            let policy = policy.clone();
            let track_relationships = track_relationships.clone();
            let audit_records = audit_records.clone();
            let sinks = sinks.clone();
            Box::pin(async move {
                if let Some(reservation_id) = live_reservation_id {
                    sap_store::reserve_quota_in_tx_with_spend(
                        tx,
                        reservation_id,
                        owner,
                        grant_user_ref.as_deref(),
                        &[sap_store::QuotaRequest {
                            dimension: "concurrent_live_sessions".into(),
                            amount: 1,
                        }],
                        86_400,
                        expected_live_cost,
                    )
                    .await?;
                }
                sap_store::create_session_tx(
                    tx,
                    owner,
                    session_id,
                    &destination,
                    draft_mode,
                    &media_type,
                    policy.clone(),
                    &track_relationships,
                )
                .await?;
                sap_store::append_model_audit_tx(tx, owner, &audit_records, &sinks).await?;
                if let Some(reservation_id) = live_reservation_id {
                    sap_store::set_session_quota_reservation_tx(
                        tx,
                        owner,
                        session_id,
                        reservation_id,
                    )
                    .await?;
                }
                sap_store::create_recording_tx(
                    tx,
                    owner,
                    recording_id,
                    session_id,
                    source,
                    title.as_deref(),
                    expected_size_bytes,
                    checksum_sha256.as_deref(),
                )
                .await?;
                if let Some(grant) = &prepared_grant {
                    let created = sap_store::create_resource_grant_tx(
                        tx,
                        grant.id,
                        grant.owner,
                        ResourceKind::Recording,
                        recording_id.0,
                        &grant.user_ref,
                        &grant.role,
                        &grant.scopes,
                        &grant.secret_hash,
                        grant.ttl_seconds,
                    )
                    .await?;
                    if !created {
                        return Err(sap_store::StoreError::NotFound(
                            "recording not found".into(),
                        ));
                    }
                }
                if let Some(user_ref) = grant_user_ref.as_deref() {
                    sap_store::set_session_user_ref_tx(tx, owner, session_id, user_ref).await?;
                }
                let created_at: String = sqlx::query_scalar(
                    "SELECT created_at::text FROM recordings \
                     WHERE id = $1 AND tenant_id = $2 AND app_id = $3",
                )
                .bind(recording_id.0)
                .bind(owner.tenant_id.0)
                .bind(owner.app_id.0)
                .fetch_one(&mut **tx)
                .await?;
                let status = derive_recording_status(true, source, &[], false);
                let mut body = json!({
                    "id": recording_id,
                    "source": source,
                    "title": title,
                    "created_at": created_at,
                    "status": status.as_str(),
                    "session_id": session_id,
                    "destination": destination,
                    "media_type": media_type,
                    "policy": policy,
                    "settings_version": policy.get("settings_version"),
                    "track_relationships": track_relationships,
                    "draft_mode": draft_mode,
                    "expected_size_bytes": expected_size_bytes,
                    "checksum_sha256": checksum_sha256,
                    "uploaded_bytes": 0,
                    "parts": [],
                    "provisional": null,
                    "drafts": [],
                    "event_cursor": 0,
                    "stream_url": format!("/v1/recordings/{recording_id}/stream"),
                    "events_url": format!("/v1/recordings/{recording_id}/events"),
                    "chunk_url": format!("/v1/recordings/{recording_id}/chunks"),
                    "finalize_url": format!("/v1/recordings/{recording_id}/finalize"),
                });
                if let Some(grant) = &prepared_grant {
                    body["grant"] = json!({
                        "id": grant.id,
                        "token": grant.token,
                        "user_ref": grant.user_ref,
                    });
                }
                let body = serde_json::to_vec(&body)
                    .map_err(|error| sap_store::StoreError::InvalidData(error.to_string()))?;
                Ok((StatusCode::OK.as_u16(), body))
            })
        })
        .await?;
    crate::idempotency::json_response(result.status, result.body)
}

#[utoipa::path(
    post,
    path = "/v1/recordings/{recording_id}/grants",
    operation_id = "createRecordingGrant",
    tag = "grants",
    summary = "Create a resource grant",
    params(("recording_id" = Uuid, Path), crate::wire::IdempotencyKeyHeader),
    request_body = crate::grants::NewGrant,
    responses((status = 200, description = "Successful response", body = crate::wire::CreatedGrant))
)]
pub(crate) async fn create_grant(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    if caller.grant().is_some() {
        return Err(ApiError::Forbidden);
    }
    let key = crate::idempotency::key(&headers)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let fingerprint = crate::idempotency::fingerprint_path(&id.to_string(), &body);
    let owner = caller.owner()?;
    crate::idempotency::precheck(
        &state.store,
        owner,
        "recordings.grants.create",
        key.as_deref(),
        &fingerprint,
    )
    .await?;
    let request: crate::grants::NewGrant = crate::idempotency::parse_json(&headers, &body)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let recording_id = RecordingId(id);
    let record = require_recording(&state, owner, recording_id).await?;
    let prepared = crate::grants::prepare_recording_grant(&caller, record.source, &request)?;
    let Some(key) = key else {
        let created = state
            .store
            .create_resource_grant(
                prepared.id,
                prepared.owner,
                ResourceKind::Recording,
                recording_id.0,
                &prepared.user_ref,
                &prepared.role,
                &prepared.scopes,
                &prepared.secret_hash,
                prepared.ttl_seconds,
            )
            .await?;
        if !created {
            return Err(ApiError::NotFound("recording not found".into()));
        }
        state
            .store
            .set_session_user_ref(owner, record.session_id, &prepared.user_ref)
            .await?;
        return Ok(Json(json!({
            "id": prepared.id,
            "token": prepared.token,
            "user_ref": prepared.user_ref,
        }))
        .into_response());
    };
    let session_id = record.session_id;
    let result = state
        .store
        .idempotent(
            owner,
            "recordings.grants.create",
            &key,
            &fingerprint,
            |tx| {
                Box::pin(async move {
                    let created = sap_store::create_resource_grant_tx(
                        tx,
                        prepared.id,
                        prepared.owner,
                        ResourceKind::Recording,
                        recording_id.0,
                        &prepared.user_ref,
                        &prepared.role,
                        &prepared.scopes,
                        &prepared.secret_hash,
                        prepared.ttl_seconds,
                    )
                    .await?;
                    if !created {
                        return Err(sap_store::StoreError::NotFound(
                            "recording not found".into(),
                        ));
                    }
                    sap_store::set_session_user_ref_tx(tx, owner, session_id, &prepared.user_ref)
                        .await?;
                    let body = serde_json::to_vec(&json!({
                        "id": prepared.id,
                        "token": prepared.token,
                        "user_ref": prepared.user_ref,
                    }))
                    .map_err(|error| sap_store::StoreError::InvalidData(error.to_string()))?;
                    Ok((StatusCode::OK.as_u16(), body))
                })
            },
        )
        .await?;
    crate::idempotency::json_response(result.status, result.body)
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ListQuery {
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub cursor: Option<Uuid>,
}

#[utoipa::path(
    get,
    path = "/v1/recordings",
    operation_id = "listRecordings",
    tag = "recordings",
    summary = "List recordings",
    params(ListQuery),
    responses((status = 200, description = "Successful response", body = crate::wire::RecordingPage))
)]
pub(crate) async fn list_recordings(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    caller.require(Action::JobsRead)?;
    let owner = caller.owner()?;
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let records = state
        .store
        .list_recordings(owner, limit, query.cursor.map(RecordingId))
        .await?;
    let mut items = Vec::with_capacity(records.len());
    for record in &records {
        let full = snapshot(&state, owner, record).await?;
        items.push(json!({
            "id": full["id"],
            "source": full["source"],
            "title": full["title"],
            "status": full["status"],
            "created_at": full["created_at"],
            "parts": full["parts"].as_array().map(|parts| parts.iter().map(|part| json!({
                "stream_id": part["stream_id"],
                "channel_index": part["channel_index"],
                "status": part["status"],
            })).collect::<Vec<_>>()),
            "event_cursor": full["event_cursor"],
        }));
    }
    let next_cursor = (records.len() as i64 == limit)
        .then(|| records.last().map(|record| record.id.0))
        .flatten();
    Ok(Json(json!({"items": items, "next_cursor": next_cursor})))
}

#[utoipa::path(
    get,
    path = "/v1/recordings/{recording_id}",
    operation_id = "getRecording",
    tag = "recordings",
    summary = "Get a recording",
    params(("recording_id" = Uuid, Path), EchoQuery),
    responses((status = 200, description = "Successful response", body = crate::wire::Recording))
)]
pub(crate) async fn get_recording(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(id): Path<Uuid>,
    Query(query): Query<EchoQuery>,
) -> Result<Json<Value>, ApiError> {
    caller.require_resource(Action::JobsRead, ResourceKind::Recording, id)?;
    let owner = caller.owner()?;
    let record = require_recording(&state, owner, RecordingId(id)).await?;
    Ok(Json(
        snapshot_with_echo(&state, owner, &record, query.include_echo.unwrap_or(false)).await?,
    ))
}

pub(crate) async fn delete_session_and_objects(
    state: &AppState,
    owner: ResourceOwner,
    session_id: SessionId,
) {
    if let Ok(Some(deletion)) = state.store.delete_session(owner, session_id).await
        && let Some(store) = state.audio_stores.get(&deletion.destination)
    {
        for key in deletion.object_keys {
            let _ = store.delete(&key).await;
        }
    }
}

#[utoipa::path(
    delete,
    path = "/v1/recordings/{recording_id}",
    operation_id = "deleteRecording",
    tag = "recordings",
    summary = "Delete a recording",
    params(("recording_id" = Uuid, Path)),
    responses((status = 204, description = "No content"))
)]
pub(crate) async fn delete_recording(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    caller.require(Action::AudioWrite)?;
    let owner = caller.owner()?;
    let session_id = state
        .store
        .get_recording(owner, RecordingId(id))
        .await?
        .map(|record| record.session_id);
    let deletion = state.store.delete_recording(owner, RecordingId(id)).await?;
    if deletion.is_some() {
        crate::recording_credentials::close_resource(
            ResourceKind::Recording,
            id,
            crate::recording_credentials::CloseReason::RecordingDeleted,
        );
        if let Some(session_id) = session_id {
            crate::recording_credentials::close_session(
                session_id,
                crate::recording_credentials::CloseReason::RecordingDeleted,
            );
        }
    }
    if let Some(deletion) = deletion {
        for audio in deletion.audio {
            if let Some(store) = state.audio_stores.get(&audio.destination) {
                let _ = store.delete(&audio.object_key).await;
            }
        }
        for (destination, key) in deletion.chunk_keys {
            if let Some(store) = state.audio_stores.get(&destination) {
                let _ = store.delete(&key).await;
            }
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/v1/recordings/{recording_id}/transcript",
    operation_id = "getRecordingTranscript",
    tag = "transcripts",
    summary = "Get a canonical transcript",
    params(("recording_id" = Uuid, Path), EchoQuery),
    responses((status = 200, description = "Successful response", body = crate::wire::RecordingTranscript))
)]
pub(crate) async fn get_transcript(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(id): Path<Uuid>,
    Query(query): Query<EchoQuery>,
) -> Result<Json<Value>, ApiError> {
    caller.require_resource(Action::TranscriptRead, ResourceKind::Recording, id)?;
    let owner = caller.owner()?;
    let record = require_recording(&state, owner, RecordingId(id)).await?;
    let snapshot =
        snapshot_with_echo(&state, owner, &record, query.include_echo.unwrap_or(false)).await?;
    Ok(Json(json!({
        "recording_id": record.id,
        "status": snapshot["status"],
        "settings_version": snapshot["settings_version"],
        "parts": snapshot["parts"].as_array().map(|parts| parts.iter().map(|part| json!({
            "stream_id": part["stream_id"],
            "channel_index": part["channel_index"],
            "status": part["status"],
            "revision": part["revision"],
            "transcript": part["transcript"],
        })).collect::<Vec<_>>()),
        "provisional": snapshot["provisional"],
        "drafts": snapshot["drafts"],
    })))
}

#[utoipa::path(
    get,
    path = "/v1/recordings/{recording_id}/transcript/revisions",
    operation_id = "listTranscriptRevisions",
    tag = "transcripts",
    summary = "List final transcript revisions",
    params(("recording_id" = Uuid, Path), RevisionQuery),
    responses((status = 200, description = "Successful response", body = crate::wire::TranscriptRevisions))
)]
pub(crate) async fn get_revisions(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(id): Path<Uuid>,
    Query(query): Query<RevisionQuery>,
) -> Result<Json<Value>, ApiError> {
    caller.require_resource(Action::TranscriptRead, ResourceKind::Recording, id)?;
    let owner = caller.owner()?;
    let record = require_recording(&state, owner, RecordingId(id)).await?;
    let record_session_version = state
        .store
        .get_session(owner, record.session_id)
        .await?
        .and_then(|session| session.policy.get("settings_version").cloned());
    let history = state
        .store
        .list_final_transcript_history(owner, record.session_id)
        .await?;
    let grouped = final_revisions(history);
    let mut revisions = Vec::new();
    for ((stream, channel), entries) in grouped {
        if let Some(filter_stream) = query.stream_id
            && filter_stream != stream
        {
            continue;
        }
        if let Some(filter_channel) = query.channel_index
            && filter_channel != channel
        {
            continue;
        }
        for entry in entries {
            let mut transcript = entry.transcript;
            crate::wire::filter_echo_json(&mut transcript, query.include_echo.unwrap_or(false));
            revisions.push(json!({
                "stream_id": stream,
                "channel_index": channel,
                "revision": entry.revision,
                "status": entry.status,
                "transcript": transcript,
                "created_at": entry.created_at,
            }));
        }
    }
    Ok(Json(
        json!({"revisions": revisions, "settings_version": record_session_version}),
    ))
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct RevisionQuery {
    #[serde(default)]
    pub stream_id: Option<u16>,
    #[serde(default)]
    pub channel_index: Option<u16>,
    #[serde(default)]
    pub include_echo: Option<bool>,
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct EchoQuery {
    #[serde(default)]
    pub include_echo: Option<bool>,
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct AudioQuery {
    #[serde(default)]
    pub stream_id: Option<u16>,
    #[serde(default)]
    pub channel_index: Option<u16>,
}

#[utoipa::path(
    get,
    path = "/v1/recordings/{recording_id}/audio",
    operation_id = "getRecordingAudio",
    tag = "recordings",
    summary = "Read or download recording audio",
    params(("recording_id" = Uuid, Path), AudioQuery),
    responses((status = 200, description = "Successful response", body = inline(crate::wire::BinaryBody), content_type = "application/octet-stream"))
)]
pub(crate) async fn get_audio(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(id): Path<Uuid>,
    Query(query): Query<AudioQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    caller.require_resource(Action::JobsRead, ResourceKind::Recording, id)?;
    let owner = caller.owner()?;
    let record = require_recording(&state, owner, RecordingId(id)).await?;
    let snapshot = snapshot(&state, owner, &record).await?;
    let audio_id = snapshot["parts"]
        .as_array()
        .and_then(|parts| {
            parts
                .iter()
                .find(|part| {
                    query
                        .stream_id
                        .is_none_or(|value| part["stream_id"].as_u64() == Some(u64::from(value)))
                        && query.channel_index.is_none_or(|value| {
                            part["channel_index"].as_u64() == Some(u64::from(value))
                        })
                })
                .and_then(|part| part["audio_id"].as_str())
        })
        .ok_or_else(|| ApiError::NotFound("recording audio not available".into()))?
        .parse::<Uuid>()
        .map_err(|_| ApiError::Internal("invalid audio id".into()))?;
    let audio = state
        .store
        .get_audio(owner, sap_domain::AudioObjectId(audio_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("recording audio not available".into()))?;
    let store = state
        .audio_stores
        .get(&audio.destination)
        .ok_or_else(|| ApiError::Unavailable("destination unavailable".into()))?;
    let mut reader = match store.get(&audio.object_key).await {
        Ok(reader) => reader,
        Err(sap_audio_store::AudioStoreError::NotFound(_)) => {
            let _ = state
                .store
                .mark_storage_object_missing_by_key(&audio.destination, &audio.object_key)
                .await;
            return Err(ApiError::NotFound(
                "recording audio no longer available".into(),
            ));
        }
        Err(error) => return Err(ApiError::Internal(error.to_string())),
    };
    let range = parse_range(
        headers
            .get(header::RANGE)
            .and_then(|value| value.to_str().ok()),
        audio.size_bytes,
    )?;
    let size = u64::try_from(audio.size_bytes).unwrap_or(0);
    let (start, end) = range.unwrap_or((0, size.saturating_sub(1)));
    let status = if range.is_some() {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let length = if audio.size_bytes == 0 {
        0
    } else {
        end.saturating_sub(start) + 1
    };
    crate::metering::record_network(
        &state.store,
        owner,
        "download",
        sap_domain::NetworkDirection::Out,
        state.audio_stores.classifier().client_class,
        length,
        None,
        None,
        None,
        Some(record.session_id.0),
        Some(record.id.0),
        None,
        None,
        format!(
            "network:download:recording:{}:{}",
            record.id.0,
            uuid::Uuid::now_v7()
        ),
    )
    .await;
    let body_stream: std::pin::Pin<
        Box<dyn futures_util::Stream<Item = Result<bytes::Bytes, std::io::Error>> + Send>,
    > = Box::pin(async_stream::try_stream! {
        if start > 0 {
            let mut remaining = start;
            let mut discard = vec![0_u8; 64 * 1024];
            while remaining > 0 {
                let want = usize::try_from(remaining.min(64 * 1024)).unwrap_or(64 * 1024);
                let read = tokio::io::AsyncReadExt::read(&mut reader, &mut discard[..want]).await?;
                if read == 0 {
                    break;
                }
                remaining -= read as u64;
            }
        }
        let mut remaining = length;
        let mut buffer = vec![0_u8; 64 * 1024];
        while remaining > 0 {
            let want = usize::try_from(remaining.min(64 * 1024)).unwrap_or(64 * 1024);
            let read = tokio::io::AsyncReadExt::read(&mut reader, &mut buffer[..want]).await?;
            if read == 0 {
                break;
            }
            remaining -= read as u64;
            yield bytes::Bytes::copy_from_slice(&buffer[..read]);
        }
    });
    let mut response = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, audio.media_type)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, length);
    if range.is_some() {
        response = response.header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{}", audio.size_bytes),
        );
    }
    response
        .body(Body::from_stream(body_stream))
        .map_err(|error| ApiError::Internal(error.to_string()))
}

fn parse_range(value: Option<&str>, size: i64) -> Result<Option<(u64, u64)>, ApiError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let Some(spec) = value.strip_prefix("bytes=") else {
        return Err(ApiError::BadRequest("unsupported range unit".into()));
    };
    let Some((start, end)) = spec.split_once('-') else {
        return Err(ApiError::BadRequest("invalid byte range".into()));
    };
    let size = u64::try_from(size).unwrap_or(0);
    if size == 0 {
        return Err(ApiError::BadRequest("empty audio has no byte range".into()));
    }
    let start = if start.is_empty() {
        let suffix = end
            .parse::<u64>()
            .map_err(|_| ApiError::BadRequest("invalid byte range".into()))?;
        size.saturating_sub(suffix)
    } else {
        start
            .parse::<u64>()
            .map_err(|_| ApiError::BadRequest("invalid byte range".into()))?
    };
    let end = if end.is_empty() {
        size - 1
    } else {
        end.parse::<u64>()
            .map_err(|_| ApiError::BadRequest("invalid byte range".into()))?
    };
    if start >= size || end < start {
        return Err(ApiError::BadRequest(
            "byte range is outside the audio".into(),
        ));
    }
    Ok(Some((start, end.min(size - 1))))
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = RetryRecordingTranscription)]
pub(crate) struct RetryRequest {
    #[serde(default)]
    #[schema(value_type = crate::wire::TranscribePolicy, nullable = false)]
    policy: Option<Value>,
}

#[utoipa::path(
    post,
    path = "/v1/recordings/{recording_id}/transcriptions",
    operation_id = "retranscribeRecording",
    tag = "transcripts",
    summary = "Request another transcription",
    params(("recording_id" = Uuid, Path), crate::wire::IdempotencyKeyHeader),
    request_body = RetryRequest,
    responses((status = 200, description = "Successful response", body = crate::wire::JobIds))
)]
pub(crate) async fn transcribe_again(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    caller.require(Action::AudioWrite)?;
    let owner = caller.owner()?;
    let key = crate::idempotency::key(&headers)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let fingerprint = crate::idempotency::fingerprint_path(&id.to_string(), &body);
    crate::idempotency::precheck(
        &state.store,
        owner,
        "recordings.transcribe_again",
        key.as_deref(),
        &fingerprint,
    )
    .await?;
    let request: RetryRequest = crate::idempotency::parse_json(&headers, &body)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let record = require_recording(&state, owner, RecordingId(id)).await?;
    let session = require_session(&state, owner, record.session_id).await?;
    if session.status == SessionStatus::Open {
        return Err(ApiError::Conflict(
            "cannot reprocess an open recording".into(),
        ));
    }
    let mut policy = match request.policy {
        None => session.policy.clone(),
        Some(mut policy) => {
            if policy.is_null() {
                policy = json!({});
            }
            let explicit_compliance = policy
                .get("compliance")
                .is_some_and(|value| !value.is_null());
            if explicit_compliance {
                crate::compliance::resolve_policy(&state, &caller, &mut policy).await?;
            } else {
                if !policy.is_object() {
                    return Err(ApiError::BadRequest("policy must be a JSON object".into()));
                }
                if let Some(compliance) = session.policy.get("compliance") {
                    policy["compliance"] = compliance.clone();
                }
            }
            policy
        }
    };
    sap_processing::normalize_policy_json(&mut policy).map_err(ApiError::BadRequest)?;
    let requirements = state.compliance.requirements_for_policy(&policy).await;
    crate::speaker_sources::validate_policy(&state, owner, &mut policy, &requirements).await?;
    crate::compliance::validate_backends(&state, caller.tenant_id, &requirements).await?;
    if let Some(object) = policy.as_object_mut() {
        object.insert(
            "settings_version".into(),
            json!(state.settings.applied_version().await),
        );
    }
    let Some(key) = key else {
        let jobs = state
            .store
            .create_session_transcription_jobs(owner, record.session_id, &policy)
            .await
            .map_err(map_transcribe_error)?;
        return Ok(Json(json!({"job_ids": jobs})).into_response());
    };
    let result = state
        .store
        .idempotent(
            owner,
            "recordings.transcribe_again",
            &key,
            &fingerprint,
            |tx| {
                Box::pin(async move {
                    let jobs = sap_store::create_session_transcription_jobs_tx(
                        tx,
                        owner,
                        record.session_id,
                        &policy,
                    )
                    .await?;
                    let body = serde_json::to_vec(&json!({"job_ids": jobs}))
                        .map_err(|error| sap_store::StoreError::InvalidData(error.to_string()))?;
                    Ok((StatusCode::OK.as_u16(), body))
                })
            },
        )
        .await
        .map_err(map_transcribe_error)?;
    crate::idempotency::json_response(result.status, result.body)
}

fn map_transcribe_error(error: sap_store::StoreError) -> ApiError {
    match error {
        sap_store::StoreError::Validation(message) => ApiError::Conflict(message),
        other => ApiError::from(other),
    }
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct EventsQuery {
    #[serde(default)]
    pub after: Option<i64>,
    #[serde(default)]
    pub limit: Option<i64>,
}

#[utoipa::path(
    get,
    path = "/v1/recordings/{recording_id}/events",
    operation_id = "listRecordingEvents",
    tag = "recordings",
    summary = "List recording events",
    params(("recording_id" = Uuid, Path), EventsQuery),
    responses((status = 200, description = "Successful response", body = crate::wire::RecordingEvents))
)]
pub(crate) async fn get_events(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(id): Path<Uuid>,
    Query(query): Query<EventsQuery>,
) -> Result<Json<Value>, ApiError> {
    caller.require_resource(Action::JobsRead, ResourceKind::Recording, id)?;
    let owner = caller.owner()?;
    let record = require_recording(&state, owner, RecordingId(id)).await?;
    let after = query.after.unwrap_or(0);
    let events = state
        .store
        .list_recording_events(owner, record.id, after, query.limit.unwrap_or(100))
        .await?;
    let cursor = events.last().map(|event| event.id).unwrap_or(after);
    Ok(Json(json!({
        "event_cursor": cursor,
        "events": events.into_iter().map(|event| json!({
            "id": event.id,
            "type": event.event_type,
            "data": event.payload,
        })).collect::<Vec<_>>(),
    })))
}

#[utoipa::path(
    post,
    path = "/v1/recordings/{recording_id}/chunks",
    operation_id = "uploadRecordingChunk",
    tag = "recordings",
    summary = "Upload a framed audio chunk",
    params(("recording_id" = Uuid, Path)),
    request_body(content = inline(crate::wire::BinaryBody), content_type = "application/octet-stream"),
    responses((status = 200, description = "Successful response", body = crate::wire::ChunkAck))
)]
pub(crate) async fn upload_http_chunk(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(id): Path<Uuid>,
    body: bytes::Bytes,
) -> Result<Json<Value>, ApiError> {
    caller.require_resource(Action::AudioWrite, ResourceKind::Recording, id)?;
    let owner = caller.owner()?;
    let record = require_recording(&state, owner, RecordingId(id)).await?;
    let chunk = parse_chunk(&body).map_err(|error| {
        if error.fatal {
            ApiError::NotFound(error.message)
        } else {
            ApiError::BadRequest(format!("{}: {}", error.code, error.message))
        }
    })?;
    let user_ref = caller.user_ref().map(str::to_owned);
    let ack = store_chunk(
        &state,
        owner,
        user_ref.as_deref(),
        record.session_id,
        &chunk,
    )
    .await
    .map_err(|error| {
        if error.fatal {
            ApiError::Unavailable(error.message)
        } else {
            ApiError::BadRequest(format!("{}: {}", error.code, error.message))
        }
    })?;
    Ok(Json(ack))
}

#[derive(Debug, Deserialize, Default, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = FinalizeRecording)]
pub(crate) struct FinalizeRequest {
    #[serde(default)]
    #[schema(pattern = "^[0-9a-fA-F]{64}$", nullable = false)]
    checksum_sha256: Option<String>,
}

#[utoipa::path(
    post,
    path = "/v1/recordings/{recording_id}/finalize",
    operation_id = "finalizeRecording",
    tag = "recordings",
    summary = "Finalize a recording",
    params(("recording_id" = Uuid, Path)),
    request_body = FinalizeRequest,
    responses((status = 200, description = "Successful response", body = crate::wire::JobIds))
)]
pub(crate) async fn finalize_http(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(id): Path<Uuid>,
    Json(request): Json<FinalizeRequest>,
) -> Result<Json<Value>, ApiError> {
    caller.require_resource(Action::AudioWrite, ResourceKind::Recording, id)?;
    let owner = caller.owner()?;
    let record = require_recording(&state, owner, RecordingId(id)).await?;
    let jobs =
        finalize_recording(&state, owner, &record, request.checksum_sha256.as_deref()).await?;
    Ok(Json(json!({"job_ids": jobs})))
}

/// Verifies upload size/checksum and closes the recording input session atomically.
pub(crate) async fn finalize_recording(
    state: &AppState,
    owner: ResourceOwner,
    record: &RecordingRecord,
    final_checksum: Option<&str>,
) -> Result<Vec<JobId>, ApiError> {
    if let Some(checksum) = final_checksum
        && !is_sha256_hex(checksum)
    {
        return Err(ApiError::BadRequest(
            "checksum_sha256 must be a 64-character hex digest".into(),
        ));
    }
    let session = require_session(state, owner, record.session_id).await?;
    let destination = session.destination.clone();
    let expected_size = record.expected_size_bytes;
    let recorded_checksum = record.checksum_sha256.clone();
    let expected_checksum = final_checksum
        .map(str::to_owned)
        .or_else(|| recorded_checksum.clone());
    let state = state.clone();
    let store = state.store.clone();
    let jobs = store
        .finalize_session_with::<_, _, ApiError>(owner, record.session_id, move |chunks| {
            let state = state.clone();
            async move {
                if chunks.is_empty() {
                    return Err(ApiError::BadRequest(
                        "recording has no committed audio".into(),
                    ));
                }
                let total_size: i64 = chunks.iter().map(|chunk| chunk.size_bytes).sum();
                if let Some(expected) = expected_size
                    && expected != total_size
                {
                    return Err(ApiError::BadRequest(format!(
                        "uploaded size {total_size} does not match declared size {expected}"
                    )));
                }
                let mut computed_checksum = None;
                if let Some(expected) = expected_checksum.as_deref() {
                    let store = state
                        .audio_stores
                        .get(&destination)
                        .ok_or_else(|| ApiError::Unavailable("destination unavailable".into()))?;
                    let mut hasher = Sha256::new();
                    for chunk in &chunks {
                        let mut reader = store.get(&chunk.object_key).await.map_err(|error| {
                            ApiError::Internal(format!("failed to read chunk: {error}"))
                        })?;
                        let mut buffer = vec![0_u8; 64 * 1024];
                        loop {
                            let read = tokio::io::AsyncReadExt::read(&mut reader, &mut buffer)
                                .await
                                .map_err(|error| {
                                    ApiError::Internal(format!("failed to read chunk: {error}"))
                                })?;
                            if read == 0 {
                                break;
                            }
                            hasher.update(&buffer[..read]);
                        }
                    }
                    let actual = hex_digest(&hasher.finalize());
                    if !actual.eq_ignore_ascii_case(expected) {
                        return Err(ApiError::BadRequest(format!(
                            "uploaded checksum {actual} does not match declared checksum {expected}"
                        )));
                    }
                    if recorded_checksum.is_none() {
                        computed_checksum = Some(actual);
                    }
                }
                Ok(computed_checksum)
            }
        })
        .await?;
    crate::recording_credentials::close_session(
        record.session_id,
        crate::recording_credentials::CloseReason::SessionClosed,
    );
    Ok(jobs)
}

fn hex_digest(bytes: &[u8]) -> String {
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

async fn require_recording(
    state: &AppState,
    owner: ResourceOwner,
    id: RecordingId,
) -> Result<RecordingRecord, ApiError> {
    state
        .store
        .get_recording(owner, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("recording not found".into()))
}

async fn require_session(
    state: &AppState,
    owner: ResourceOwner,
    id: SessionId,
) -> Result<SessionRecord, ApiError> {
    state
        .store
        .get_session(owner, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("session not found".into()))
}

type FinalHistoryRow = (Option<u16>, Option<u16>, String, Value, String);

struct PartRevision {
    revision: usize,
    status: String,
    transcript: Value,
    created_at: String,
}

fn final_revisions(history: Vec<FinalHistoryRow>) -> BTreeMap<(u16, u16), Vec<PartRevision>> {
    let mut totals: BTreeMap<(u16, u16), usize> = BTreeMap::new();
    for (stream, channel, _, _, _) in &history {
        *totals
            .entry((stream.unwrap_or(0), channel.unwrap_or(0)))
            .or_default() += 1;
    }
    let mut seen: BTreeMap<(u16, u16), usize> = BTreeMap::new();
    let mut grouped: BTreeMap<(u16, u16), Vec<PartRevision>> = BTreeMap::new();
    for (stream, channel, status, transcript, created_at) in history {
        let key = (stream.unwrap_or(0), channel.unwrap_or(0));
        let index = seen.entry(key).or_default();
        let total = totals.get(&key).copied().unwrap_or(1);
        let revision = total.saturating_sub(*index);
        *index += 1;
        grouped.entry(key).or_default().push(PartRevision {
            revision,
            status,
            transcript,
            created_at,
        });
    }
    grouped
}

/// Builds the default recording snapshot with echo utterances hidden.
pub(crate) async fn snapshot(
    state: &AppState,
    owner: ResourceOwner,
    record: &RecordingRecord,
) -> Result<Value, ApiError> {
    snapshot_with_echo(state, owner, record, false).await
}

/// Builds the full recording state snapshot shared by REST and WebSocket clients.
pub(crate) async fn snapshot_with_echo(
    state: &AppState,
    owner: ResourceOwner,
    record: &RecordingRecord,
    include_echo: bool,
) -> Result<Value, ApiError> {
    let session = require_session(state, owner, record.session_id).await?;
    let progress = state
        .store
        .upload_progress(owner, record.session_id)
        .await?;
    let job_rows = sqlx::query(
        "SELECT sj.stream_id, sj.channel_index, j.id, j.status, j.audio_id \
         FROM session_jobs sj JOIN jobs j ON j.id = sj.job_id \
         WHERE sj.session_id = $1 AND sj.tenant_id = $2 AND sj.app_id = $3 \
         ORDER BY sj.stream_id, sj.channel_index",
    )
    .bind(record.session_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_all(state.store.pool())
    .await
    .map_err(sap_store::StoreError::Database)?;
    struct JobPart {
        id: Uuid,
        status: String,
        audio_id: Option<Uuid>,
    }
    let mut jobs: BTreeMap<(u16, u16), JobPart> = BTreeMap::new();
    for row in &job_rows {
        use sqlx::Row;
        let stream = u16::try_from(row.try_get::<i32, _>("stream_id").unwrap_or(0)).unwrap_or(0);
        let channel =
            u16::try_from(row.try_get::<i32, _>("channel_index").unwrap_or(0)).unwrap_or(0);
        jobs.insert(
            (stream, channel),
            JobPart {
                id: row.try_get("id").unwrap_or_else(|_| Uuid::nil()),
                status: row.try_get("status").unwrap_or_default(),
                audio_id: row.try_get("audio_id").unwrap_or(None),
            },
        );
    }
    let history = state
        .store
        .list_final_transcript_history(owner, record.session_id)
        .await?;
    let revision_map = final_revisions(history);
    let progress_map: BTreeMap<(u16, u16), &sap_store::UploadPartProgress> = progress
        .iter()
        .map(|part| ((part.stream_id, part.channel_index), part))
        .collect();
    let mut keys: BTreeSet<(u16, u16)> = BTreeSet::new();
    keys.extend(progress_map.keys().copied());
    keys.extend(jobs.keys().copied());
    let input_open = session.status == SessionStatus::Open;
    let mut processing = false;
    let mut part_statuses = Vec::with_capacity(keys.len());
    let mut parts = Vec::with_capacity(keys.len());
    for key in keys {
        let job = jobs.get(&key);
        let job_active = job.is_some_and(|job| matches!(job.status.as_str(), "queued" | "running"));
        if job_active {
            processing = true;
        }
        let revisions = revision_map.get(&key);
        let final_entry =
            revisions.and_then(|entries| entries.iter().find(|entry| entry.status == "final"));
        let status = if final_entry.is_some() {
            RecordingPartStatus::Ready
        } else if job.is_some_and(|job| job.status == "failed") {
            RecordingPartStatus::Failed
        } else if input_open {
            if progress_map.contains_key(&key) {
                RecordingPartStatus::Uploading
            } else {
                RecordingPartStatus::AwaitingUpload
            }
        } else if job_active || job.is_some() || progress_map.contains_key(&key) {
            RecordingPartStatus::Processing
        } else {
            RecordingPartStatus::AwaitingUpload
        };
        part_statuses.push(status);
        let progress = progress_map.get(&key).copied();
        let mut transcript = final_entry.map(|entry| entry.transcript.clone());
        if let Some(transcript) = &mut transcript {
            crate::wire::filter_echo_json(transcript, include_echo);
        }
        parts.push(json!({
            "stream_id": key.0,
            "channel_index": key.1,
            "status": status.as_str(),
            "audio_id": job.and_then(|job| job.audio_id),
            "job_id": job.map(|job| job.id),
            "job_status": job.map(|job| job.status.as_str()),
            "acked_chunks": progress.map_or(0, |part| part.acked_chunks),
            "next_sequence": progress.map_or(0, |part| part.next_sequence),
            "bytes_acked": progress.map_or(0, |part| part.bytes_acked),
            "revision": revisions.map_or(0, Vec::len),
            "transcript": transcript,
        }));
    }
    let echo_active: bool = sqlx::query_scalar(
        "SELECT EXISTS ( \
             SELECT 1 FROM jobs j JOIN work_items w ON w.job_id = j.id \
             WHERE j.session_id = $1 AND j.tenant_id = $2 AND j.app_id = $3 \
               AND w.kind = 'track_echo' AND w.status IN ('pending', 'leased') \
         )",
    )
    .bind(record.session_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_one(state.store.pool())
    .await
    .map_err(sap_store::StoreError::Database)?;
    if echo_active {
        processing = true;
    }
    let status = derive_recording_status(input_open, record.source, &part_statuses, processing);
    let provisional = state
        .store
        .get_session_provisional_transcript(owner, record.session_id)
        .await?;
    let drafts = state.store.list_drafts(owner, record.session_id).await?;
    let event_cursor = state
        .store
        .latest_recording_event_id(owner, record.id)
        .await?;
    Ok(json!({
        "id": record.id,
        "source": record.source,
        "title": record.title,
        "created_at": record.created_at,
        "status": status.as_str(),
        "session_id": record.session_id,
        "destination": session.destination,
        "media_type": session.media_type,
        "policy": session.policy,
        "settings_version": session.policy.get("settings_version"),
        "track_relationships": session.track_relationships,
        "draft_mode": session.draft_mode,
        "expected_size_bytes": record.expected_size_bytes,
        "checksum_sha256": record.checksum_sha256,
        "uploaded_bytes": progress.iter().map(|part| part.bytes_acked).sum::<i64>(),
        "parts": parts,
        "provisional": provisional,
        "drafts": drafts,
        "event_cursor": event_cursor,
        "stream_url": format!("/v1/recordings/{}/stream", record.id),
        "events_url": format!("/v1/recordings/{}/events", record.id),
        "chunk_url": format!("/v1/recordings/{}/chunks", record.id),
        "finalize_url": format!("/v1/recordings/{}/finalize", record.id),
    }))
}
