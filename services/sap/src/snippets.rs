use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use sap_domain::{AudioObject, AudioObjectId, SpeakerId, SpeakerSampleId};
use sap_processing::AudioInput;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api::{ApiError, AppState};

const MAX_SAMPLE_BYTES: usize = 10 * 1024 * 1024;

#[derive(Deserialize)]
pub(crate) struct CreateSpeaker {
    external_id: String,
    display_name: Option<String>,
}

pub(crate) async fn create_speaker(
    State(state): State<AppState>,
    Json(request): Json<CreateSpeaker>,
) -> Result<Json<Value>, ApiError> {
    let id = state
        .store
        .create_speaker(&request.external_id, request.display_name.as_deref())
        .await
        .map_err(|error| match error {
            sap_store::StoreError::Validation(message) => ApiError::BadRequest(message),
            other => ApiError::from(other),
        })?;
    Ok(Json(json!({"id": id, "external_id": request.external_id})))
}

pub(crate) async fn get_speaker(
    State(state): State<AppState>,
    Path(speaker_id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let speaker = state
        .store
        .get_speaker(SpeakerId(speaker_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("speaker not found".into()))?;
    let samples = state.store.list_speaker_samples(speaker.id).await?;
    Ok(Json(json!({
        "id": speaker.id,
        "external_id": speaker.external_id,
        "display_name": speaker.display_name,
        "samples": samples.into_iter().map(|sample| json!({
            "id": sample.id,
            "audio_id": sample.audio.id,
            "media_type": sample.audio.media_type,
            "size_bytes": sample.audio.size_bytes,
        })).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
pub(crate) struct SampleQuery {
    destination: Option<String>,
}

pub(crate) async fn add_sample(
    State(state): State<AppState>,
    Path(speaker_id): Path<Uuid>,
    Query(query): Query<SampleQuery>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<Value>, ApiError> {
    let speaker_id = SpeakerId(speaker_id);
    if state.store.get_speaker(speaker_id).await?.is_none() {
        return Err(ApiError::NotFound("speaker not found".into()));
    }
    let embedder = state
        .embedder
        .as_ref()
        .ok_or_else(|| ApiError::Unavailable("embedding service is not configured".into()))?;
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
    let audio_store = state
        .audio_stores
        .get(&destination)
        .ok_or_else(|| ApiError::BadRequest(format!("unknown destination '{destination}'")))?;
    let audio_id = AudioObjectId::new();
    let key = format!("speakers/{speaker_id}/samples/{audio_id}");
    let mut reader: &[u8] = &bytes;
    let stored = audio_store
        .put(&key, &mut reader)
        .await
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let embedding = match embedder
        .embed(AudioInput {
            bytes: &bytes,
            media_type: &media_type,
        })
        .await
    {
        Ok(embedding) => embedding,
        Err(error) => {
            let _ = audio_store.delete(&key).await;
            return Err(ApiError::BadRequest(format!("embedding failed: {error}")));
        }
    };
    let audio = AudioObject {
        id: audio_id,
        destination,
        object_key: key.clone(),
        media_type,
        size_bytes: i64::try_from(stored.size)
            .map_err(|_| ApiError::Internal("sample is too large".into()))?,
    };
    let sample_id = match state
        .store
        .add_speaker_sample(speaker_id, &audio, &embedding)
        .await
    {
        Ok(id) => id,
        Err(error) => {
            let _ = audio_store.delete(&key).await;
            return Err(ApiError::from(error));
        }
    };
    Ok(Json(json!({"id": sample_id, "audio_id": audio_id})))
}

pub(crate) async fn delete_sample(
    State(state): State<AppState>,
    Path((speaker_id, sample_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let object = state
        .store
        .delete_speaker_sample(SpeakerId(speaker_id), SpeakerSampleId(sample_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("sample not found".into()))?;
    if let Some(store) = state.audio_stores.get(&object.destination) {
        let _ = store.delete(&object.object_key).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn delete_speaker(
    State(state): State<AppState>,
    Path(speaker_id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let id = SpeakerId(speaker_id);
    if state.store.get_speaker(id).await?.is_none() {
        return Err(ApiError::NotFound("speaker not found".into()));
    }
    let objects = state.store.delete_speaker(id).await?;
    for object in objects {
        if let Some(store) = state.audio_stores.get(&object.destination) {
            let _ = store.delete(&object.object_key).await;
        }
    }
    Ok(StatusCode::NO_CONTENT)
}
