use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use sap_domain::{AudioObject, AudioObjectId, ResourceKind, SpeakerId, SpeakerSampleId};
use sap_processing::AudioInput;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{Action, AuthCaller};

const MAX_SAMPLE_BYTES: usize = 10 * 1024 * 1024;

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateSpeaker {
    #[schema(min_length = 1)]
    external_id: String,
    display_name: Option<String>,
    #[serde(default)]
    #[schema(value_type = Option<crate::wire::CandidateNames>)]
    candidate_names: Option<Vec<String>>,
    #[serde(default)]
    grant: Option<crate::grants::NewGrant>,
}

#[utoipa::path(
    post,
    path = "/v1/speakers",
    operation_id = "createSpeaker",
    tag = "speakers",
    summary = "Create a speaker",
    params(crate::wire::IdempotencyKeyHeader),
    request_body = CreateSpeaker,
    responses((status = 200, description = "Successful response", body = crate::wire::CreatedSpeaker))
)]
pub(crate) async fn create_speaker(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    caller.require(Action::SnippetsWrite)?;
    let owner = caller.owner()?;
    let key = crate::idempotency::key(&headers)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let fingerprint = crate::idempotency::fingerprint(&body);
    crate::idempotency::precheck(
        &state.store,
        owner,
        "speakers.create",
        key.as_deref(),
        &fingerprint,
    )
    .await?;
    let request: CreateSpeaker = crate::idempotency::parse_json(&headers, &body)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let prepared_grant = request
        .grant
        .as_ref()
        .map(|grant| crate::grants::prepare_speaker_grant(&caller, grant))
        .transpose()?;
    let candidate_names = request.candidate_names.unwrap_or_default();
    let speaker_user_ref = prepared_grant
        .as_ref()
        .map(|grant| grant.user_ref.clone())
        .or_else(|| caller.user_ref().map(str::to_owned));
    let Some(key) = key else {
        let id = state
            .store
            .create_speaker_for_user(
                owner,
                &request.external_id,
                request.display_name.as_deref(),
                &candidate_names,
                speaker_user_ref.as_deref(),
            )
            .await
            .map_err(map_speaker_error)?;
        let mut body = json!({
            "id": id,
            "external_id": request.external_id,
            "candidate_names": candidate_names,
        });
        if let Some(request_grant) = &request.grant {
            let (grant_id, token) = match prepared_grant {
                Some(prepared) => {
                    match crate::grants::insert_speaker_grant(&state, prepared, id.0).await {
                        Ok(grant) => grant,
                        Err(error) => {
                            let _ = state.store.delete_speaker(owner, id).await;
                            return Err(error);
                        }
                    }
                }
                None => {
                    crate::grants::issue_speaker_grant(&state, &caller, id.0, request_grant).await?
                }
            };
            body["grant"] = json!({
                "id": grant_id,
                "token": token,
                "user_ref": request_grant.user_ref,
            });
        }
        return Ok(Json(body).into_response());
    };
    let id = SpeakerId::new();
    let result = state
        .store
        .idempotent(owner, "speakers.create", &key, &fingerprint, |tx| {
            let candidate_names = candidate_names.clone();
            let speaker_user_ref = speaker_user_ref.clone();
            Box::pin(async move {
                sap_store::create_speaker_with_user_ref_tx(
                    tx,
                    owner,
                    id,
                    &request.external_id,
                    request.display_name.as_deref(),
                    &candidate_names,
                    speaker_user_ref.as_deref(),
                )
                .await?;
                let mut response = json!({
                    "id": id,
                    "external_id": request.external_id,
                    "candidate_names": candidate_names,
                });
                if let Some(grant) = &prepared_grant {
                    let created = sap_store::create_resource_grant_tx(
                        tx,
                        grant.id,
                        grant.owner,
                        ResourceKind::Speaker,
                        id.0,
                        &grant.user_ref,
                        &grant.role,
                        &grant.scopes,
                        &grant.secret_hash,
                        grant.ttl_seconds,
                    )
                    .await?;
                    if !created {
                        return Err(sap_store::StoreError::NotFound("speaker not found".into()));
                    }
                    response["grant"] = json!({
                        "id": grant.id,
                        "token": grant.token,
                        "user_ref": grant.user_ref,
                    });
                }
                let body = serde_json::to_vec(&response)
                    .map_err(|error| sap_store::StoreError::InvalidData(error.to_string()))?;
                Ok((StatusCode::OK.as_u16(), body))
            })
        })
        .await
        .map_err(map_speaker_error)?;
    crate::idempotency::json_response(result.status, result.body)
}

fn map_speaker_error(error: sap_store::StoreError) -> ApiError {
    match error {
        sap_store::StoreError::Validation(message) => ApiError::BadRequest(message),
        other => ApiError::from(other),
    }
}

#[utoipa::path(
    post,
    path = "/v1/speakers/{speaker_id}/grants",
    operation_id = "createSpeakerGrant",
    tag = "grants",
    summary = "Create a speaker grant",
    params(("speaker_id" = Uuid, Path), crate::wire::IdempotencyKeyHeader),
    request_body = crate::grants::NewGrant,
    responses((status = 200, description = "Successful response", body = crate::wire::CreatedGrant))
)]
pub(crate) async fn create_speaker_grant(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(speaker_id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    if caller.grant().is_some() {
        return Err(ApiError::Forbidden);
    }
    let key = crate::idempotency::key(&headers)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let fingerprint =
        crate::idempotency::fingerprint_path(&format!("/v1/speakers/{speaker_id}/grants"), &body);
    let owner = caller.owner()?;
    crate::idempotency::precheck(
        &state.store,
        owner,
        "speakers.grants.create",
        key.as_deref(),
        &fingerprint,
    )
    .await?;
    let request: crate::grants::NewGrant = crate::idempotency::parse_json(&headers, &body)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let prepared = crate::grants::prepare_speaker_grant(&caller, &request)?;
    if state
        .store
        .get_speaker(owner, SpeakerId(speaker_id))
        .await?
        .is_none()
    {
        return Err(ApiError::NotFound("speaker not found".into()));
    }
    let Some(key) = key else {
        let (grant_id, token) =
            crate::grants::insert_speaker_grant(&state, prepared, speaker_id).await?;
        return Ok(
            Json(json!({"id": grant_id, "token": token, "user_ref": request.user_ref}))
                .into_response(),
        );
    };
    let result = state
        .store
        .idempotent(owner, "speakers.grants.create", &key, &fingerprint, |tx| {
            Box::pin(async move {
                let created = sap_store::create_resource_grant_tx(
                    tx,
                    prepared.id,
                    prepared.owner,
                    ResourceKind::Speaker,
                    speaker_id,
                    &prepared.user_ref,
                    &prepared.role,
                    &prepared.scopes,
                    &prepared.secret_hash,
                    prepared.ttl_seconds,
                )
                .await?;
                if !created {
                    return Err(sap_store::StoreError::NotFound("speaker not found".into()));
                }
                let body = serde_json::to_vec(&json!({
                    "id": prepared.id,
                    "token": prepared.token,
                    "user_ref": prepared.user_ref,
                }))
                .map_err(|error| sap_store::StoreError::InvalidData(error.to_string()))?;
                Ok((StatusCode::OK.as_u16(), body))
            })
        })
        .await?;
    crate::idempotency::json_response(result.status, result.body)
}

#[utoipa::path(
    get,
    path = "/v1/speakers/{speaker_id}",
    operation_id = "getSpeaker",
    tag = "speakers",
    summary = "Get a speaker",
    params(("speaker_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = crate::wire::SpeakerRecord))
)]
pub(crate) async fn get_speaker(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(speaker_id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    caller.require_resource(Action::SnippetsRead, ResourceKind::Speaker, speaker_id)?;
    let owner = caller.owner()?;
    let speaker = state
        .store
        .get_speaker(owner, SpeakerId(speaker_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("speaker not found".into()))?;
    let samples = state.store.list_speaker_samples(owner, speaker.id).await?;
    Ok(Json(json!({
        "id": speaker.id,
        "external_id": speaker.external_id,
        "display_name": speaker.display_name,
        "candidate_names": speaker.candidate_names,
        "samples": samples.into_iter().map(|sample| json!({
            "id": sample.id,
            "audio_id": sample.audio.id,
            "media_type": sample.audio.media_type,
            "size_bytes": sample.audio.size_bytes,
        })).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct SampleQuery {
    pub destination: Option<String>,
}

#[utoipa::path(
    post,
    path = "/v1/speakers/{speaker_id}/samples",
    operation_id = "addSpeakerSample",
    tag = "speakers",
    summary = "Add a speaker sample",
    params(("speaker_id" = Uuid, Path), SampleQuery),
    request_body(content = inline(crate::wire::BinaryBody), content_type = "application/octet-stream"),
    responses((status = 200, description = "Successful response", body = crate::wire::AddedSpeakerSample))
)]
pub(crate) async fn add_sample(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(speaker_id): Path<Uuid>,
    Query(query): Query<SampleQuery>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<Value>, ApiError> {
    caller.require_resource(Action::SnippetsWrite, ResourceKind::Speaker, speaker_id)?;
    let owner = caller.owner()?;
    let speaker_id = SpeakerId(speaker_id);
    if state.store.get_speaker(owner, speaker_id).await?.is_none() {
        return Err(ApiError::NotFound("speaker not found".into()));
    }
    let embedder = state
        .embedder
        .as_ref()
        .ok_or_else(|| ApiError::Unavailable("embedding service is not configured".into()))?;
    let defaults = state
        .compliance
        .effective_settings()
        .await
        .default_requirements();
    state
        .compliance
        .check_profiles(&defaults)
        .map_err(|error| ApiError::Unavailable(error.to_string()))?;
    let bytes = axum::body::to_bytes(body, MAX_SAMPLE_BYTES)
        .await
        .map_err(|_| ApiError::BadRequest("sample exceeds 10 MiB".into()))?;
    let media_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("audio/wav")
        .to_owned();
    let destination = query
        .destination
        .unwrap_or_else(|| state.audio_stores.default_name().to_owned());
    if !state
        .store
        .destination_allowed(owner.app_id, &destination)
        .await?
    {
        return Err(ApiError::Forbidden);
    }
    let audio_store = state
        .audio_stores
        .get(&destination)
        .ok_or_else(|| ApiError::BadRequest(format!("unknown destination '{destination}'")))?;
    let user_ref = caller.user_ref().map(str::to_owned);
    let expected_cost =
        crate::spend::expected_embed_cost(&state, owner.tenant_id, bytes.len() as u64, &media_type)
            .await;
    let reservation = crate::quotas::Reservation::create_with_cost(
        &state,
        owner,
        user_ref.as_deref(),
        "uploaded_bytes_month",
        i64::try_from(bytes.len()).unwrap_or(i64::MAX),
        300,
        expected_cost,
    )
    .await?;
    let audio_id = AudioObjectId::new();
    let key = format!("speakers/{speaker_id}/samples/{audio_id}");
    crate::metering::begin_object_upload(
        &state.store,
        owner,
        user_ref.as_deref(),
        &destination,
        &key,
        sap_store::StorageObjectKind::Audio,
        None,
        None,
    )
    .await;
    let mut reader: &[u8] = &bytes;
    let stored = audio_store
        .put(&key, &mut reader)
        .await
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let attribution = sap_telemetry::MeasurementAttribution {
        tenant_id: Some(owner.tenant_id.0),
        app_id: Some(owner.app_id.0),
        user_ref: user_ref.clone(),
        resource_kind: Some("speaker".into()),
        resource_id: Some(speaker_id.0),
        machine: Some(sap_telemetry::machine_id()),
        key_prefix: Some(format!("embed:{}", audio_id.0)),
        ..sap_telemetry::MeasurementAttribution::default()
    };
    let embedding = match sap_telemetry::with_measurement_attribution(
        attribution,
        embedder.embed(AudioInput {
            bytes: &bytes,
            media_type: &media_type,
        }),
    )
    .await
    {
        Ok(embedding) => embedding,
        Err(error) => {
            let _ = audio_store.delete(&key).await;
            let _ = state.store.abort_storage_object(&destination, &key).await;
            return Err(ApiError::BadRequest(format!("embedding failed: {error}")));
        }
    };
    let audio = AudioObject {
        id: audio_id,
        destination: destination.clone(),
        object_key: key.clone(),
        media_type,
        size_bytes: i64::try_from(stored.size)
            .map_err(|_| ApiError::Internal("sample is too large".into()))?,
    };
    let sample_id = match state
        .store
        .add_speaker_sample(owner, speaker_id, &audio, &embedding, &embedder.model_id())
        .await
    {
        Ok(id) => id,
        Err(error) => {
            let _ = audio_store.delete(&key).await;
            let _ = state.store.abort_storage_object(&destination, &key).await;
            return Err(ApiError::from(error));
        }
    };
    let embed_usage = sap_store::NewUsageRecord::new(
        owner,
        "embed",
        sap_domain::usage_dimensions::AUDIO_SECONDS,
        crate::usage::estimate_audio_seconds(audio.size_bytes as u64, &audio.media_type),
        sap_domain::UsageQuality::Estimated,
    )
    .key(format!("embed:speaker_sample:{}:audio_seconds", audio_id.0))
    .user_ref(user_ref.as_deref())
    .resource("speaker", speaker_id.0)
    .model(Some(embedder.model_id()), None);
    let upload_usage = sap_store::NewUsageRecord::new(
        owner,
        "upload_audio",
        sap_domain::usage_dimensions::BYTES,
        audio.size_bytes as f64,
        sap_domain::UsageQuality::Measured,
    )
    .key(format!("upload_audio:speaker_sample:{}:bytes", audio_id.0))
    .user_ref(user_ref.as_deref())
    .resource("speaker", speaker_id.0);
    state
        .store
        .append_usage_records(&[embed_usage, upload_usage])
        .await?;
    let _ = state
        .store
        .record_network_transfer(&sap_store::NetworkTransfer {
            owner,
            category: "upload".into(),
            direction: sap_domain::NetworkDirection::In,
            class: state.audio_stores.classifier().client_class,
            bytes: bytes.len() as u64,
            destination: None,
            user_ref,
            job_id: None,
            session_id: None,
            recording_id: None,
            conversation_id: None,
            idempotency_key: format!("network:upload_speaker_sample:{}:in", audio_id.0),
            occurred_at: None,
            machine: None,
            model: None,
            quality: sap_domain::UsageQuality::Measured,
        })
        .await;
    reservation.commit().await?;
    Ok(Json(json!({"id": sample_id, "audio_id": audio_id})))
}

#[utoipa::path(
    delete,
    path = "/v1/speakers/{speaker_id}/samples/{sample_id}",
    operation_id = "deleteSpeakerSample",
    tag = "speakers",
    summary = "Delete a speaker sample",
    params(("speaker_id" = Uuid, Path), ("sample_id" = Uuid, Path)),
    responses((status = 204, description = "No content"))
)]
pub(crate) async fn delete_sample(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path((speaker_id, sample_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    caller.require_resource(Action::SnippetsWrite, ResourceKind::Speaker, speaker_id)?;
    let owner = caller.owner()?;
    let object = state
        .store
        .delete_speaker_sample(owner, SpeakerId(speaker_id), SpeakerSampleId(sample_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("sample not found".into()))?;
    if let Some(store) = state.audio_stores.get(&object.destination) {
        let _ = store.delete(&object.object_key).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    delete,
    path = "/v1/speakers/{speaker_id}",
    operation_id = "deleteSpeaker",
    tag = "speakers",
    summary = "Delete a speaker",
    params(("speaker_id" = Uuid, Path)),
    responses((status = 204, description = "No content"))
)]
pub(crate) async fn delete_speaker(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(speaker_id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    caller.require(Action::SnippetsWrite)?;
    let owner = caller.owner()?;
    let id = SpeakerId(speaker_id);
    if state.store.get_speaker(owner, id).await?.is_none() {
        return Err(ApiError::NotFound("speaker not found".into()));
    }
    let objects = state.store.delete_speaker(owner, id).await?;
    for object in objects {
        if let Some(store) = state.audio_stores.get(&object.destination) {
            let _ = store.delete(&object.object_key).await;
        }
    }
    Ok(StatusCode::NO_CONTENT)
}
