use std::io;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use futures_util::TryStreamExt;
use sap_audio_store::AudioStoreRegistry;
use sap_domain::{AudioObject, AudioObjectId, JobId};
use sap_processing::{Embedder, Transcriber};
use sap_store::Store;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::io::StreamReader;
use uuid::Uuid;

#[derive(Clone)]
pub struct AppState {
    pub store: Store,
    pub audio_stores: AudioStoreRegistry,
    pub embedder: Option<Arc<dyn Embedder>>,
    pub live_transcriber: Option<Arc<dyn Transcriber>>,
    pub tts: Option<Arc<crate::tts::TtsService>>,
    pub agent: Option<Arc<crate::agent::AgentService>>,
    pub acoustic_wake: Option<Arc<dyn sap_wake::AcousticWakeBackend>>,
    pub models: Option<Arc<crate::models::ModelStore>>,
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/v1/models", get(crate::models::manifest))
        .route(
            "/v1/models/:model_id/files/:file_name",
            get(crate::models::serve_file),
        )
        .route("/v1/audio", post(upload_audio))
        .route("/v1/jobs", post(create_job))
        .route("/v1/jobs/:job_id", get(get_job))
        .route("/v1/sessions", post(crate::session::create_session))
        .route("/v1/sessions/:session_id", get(crate::session::get_session))
        .route(
            "/v1/sessions/:session_id/stream",
            get(crate::session::attach_stream),
        )
        .route(
            "/v1/sessions/:session_id/transcript",
            get(crate::session::get_transcript),
        )
        .route(
            "/v1/recordings",
            post(crate::recordings::create_recording).get(crate::recordings::list_recordings),
        )
        .route(
            "/v1/recordings/:recording_id",
            get(crate::recordings::get_recording).delete(crate::recordings::delete_recording),
        )
        .route(
            "/v1/recordings/:recording_id/transcript",
            get(crate::recordings::get_transcript),
        )
        .route(
            "/v1/recordings/:recording_id/transcript/revisions",
            get(crate::recordings::get_revisions),
        )
        .route(
            "/v1/recordings/:recording_id/audio",
            get(crate::recordings::get_audio),
        )
        .route(
            "/v1/recordings/:recording_id/transcriptions",
            post(crate::recordings::transcribe_again),
        )
        .route(
            "/v1/recordings/:recording_id/events",
            get(crate::recordings::get_events),
        )
        .route(
            "/v1/recordings/:recording_id/events/stream",
            get(crate::recording_stream::attach_events_stream),
        )
        .route(
            "/v1/recordings/:recording_id/stream",
            get(crate::recording_stream::attach_recording_stream),
        )
        .route(
            "/v1/recordings/:recording_id/chunks",
            post(crate::recordings::upload_http_chunk),
        )
        .route(
            "/v1/recordings/:recording_id/finalize",
            post(crate::recordings::finalize_http),
        )
        .route("/v1/speakers", post(crate::snippets::create_speaker))
        .route(
            "/v1/speakers/:speaker_id",
            get(crate::snippets::get_speaker).delete(crate::snippets::delete_speaker),
        )
        .route(
            "/v1/speakers/:speaker_id/samples",
            post(crate::snippets::add_sample),
        )
        .route(
            "/v1/speakers/:speaker_id/samples/:sample_id",
            delete(crate::snippets::delete_sample),
        )
        .route("/v1/tts/stream", post(crate::tts::tts_stream))
        .route(
            "/v1/tts/stream/:request_id/cancel",
            post(crate::tts::cancel_tts),
        )
        .route(
            "/v1/conversations",
            post(crate::conversations::create_conversation),
        )
        .route(
            "/v1/conversations/:conversation_id",
            get(crate::conversations::get_conversation),
        )
        .route(
            "/v1/conversations/:conversation_id/stop",
            post(crate::conversations::stop_conversation),
        )
        .route(
            "/v1/conversations/:conversation_id/stream",
            get(crate::conversations::attach_stream),
        )
        .route(
            "/v1/conversations/:conversation_id/turns",
            post(crate::conversations::create_turn),
        )
        .route(
            "/v1/conversations/:conversation_id/turns/:turn_id/audio",
            post(crate::conversations::turn_audio),
        )
        .with_state(state)
}

async fn health() -> &'static str {
    "ok"
}

#[derive(Deserialize)]
struct UploadQuery {
    destination: Option<String>,
}

async fn upload_audio(
    State(state): State<AppState>,
    Query(query): Query<UploadQuery>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<Value>, ApiError> {
    let destination = query
        .destination
        .unwrap_or_else(|| state.audio_stores.default_name().to_owned());
    let audio_store = state
        .audio_stores
        .get(&destination)
        .ok_or_else(|| ApiError::BadRequest(format!("unknown destination '{destination}'")))?;
    let media_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let id = AudioObjectId::new();
    let key = id.to_string();
    let stream = body
        .into_data_stream()
        .map_err(|error| io::Error::other(error.to_string()));
    let mut reader = StreamReader::new(stream);
    let stored = audio_store
        .put(&key, &mut reader)
        .await
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    let size_bytes = i64::try_from(stored.size)
        .map_err(|_| ApiError::Internal("audio object is too large".into()))?;
    let audio = AudioObject {
        id,
        destination: destination.clone(),
        object_key: key.clone(),
        media_type: media_type.clone(),
        size_bytes,
    };
    let session_id = match state
        .store
        .create_session(
            &destination,
            sap_domain::DraftMode::Server,
            &media_type,
            json!({}),
        )
        .await
    {
        Ok(session_id) => session_id,
        Err(error) => {
            let _ = audio_store.delete(&key).await;
            return Err(error.into());
        }
    };
    let recording_id = match state
        .store
        .create_recording(
            session_id,
            sap_domain::RecordingSource::Upload,
            None,
            Some(size_bytes),
            None,
        )
        .await
    {
        Ok(recording_id) => recording_id,
        Err(error) => {
            let _ = audio_store.delete(&key).await;
            return Err(error.into());
        }
    };
    if let Err(error) = state.store.create_audio_linked(&audio, session_id).await {
        let _ = audio_store.delete(&key).await;
        return Err(error.into());
    }
    Ok(Json(json!({
        "id": id,
        "size_bytes": size_bytes,
        "recording_id": recording_id,
    })))
}

#[derive(Deserialize)]
struct CreateJob {
    audio_id: AudioObjectId,
    #[serde(default)]
    policy: Value,
    #[serde(default)]
    queue: Option<String>,
    #[serde(default)]
    priority: Option<i16>,
}

async fn create_job(
    State(state): State<AppState>,
    Json(request): Json<CreateJob>,
) -> Result<Json<Value>, ApiError> {
    if state.store.get_audio(request.audio_id).await?.is_none() {
        return Err(ApiError::NotFound("audio object not found".into()));
    }
    let policy = if request.policy.is_null() {
        json!({})
    } else {
        request.policy
    };
    let queue = request.queue.unwrap_or_else(|| "default".into());
    let priority = request.priority.unwrap_or(0);
    let id = state
        .store
        .create_job_in(request.audio_id, policy, &queue, priority)
        .await
        .map_err(|error| match error {
            sap_store::StoreError::Validation(message) => ApiError::BadRequest(message),
            other => ApiError::from(other),
        })?;
    Ok(Json(
        json!({"id": id, "queue": queue, "priority": priority}),
    ))
}

async fn get_job(
    State(state): State<AppState>,
    Path(job_id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let snapshot = state
        .store
        .get_job(JobId(job_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("job not found".into()))?;
    Ok(Json(json!({
        "id": snapshot.job.id,
        "audio_id": snapshot.job.audio_id,
        "status": snapshot.job.status,
        "result": snapshot.result,
        "error": snapshot.last_error,
    })))
}

#[derive(Debug)]
pub(crate) enum ApiError {
    BadRequest(String),
    Conflict(String),
    NotFound(String),
    Unavailable(String),
    Upstream(String),
    Internal(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadRequest(message)
            | Self::Conflict(message)
            | Self::NotFound(message)
            | Self::Unavailable(message)
            | Self::Upstream(message) => formatter.write_str(message),
            Self::Internal(_) => formatter.write_str("internal server error"),
        }
    }
}

impl From<sap_store::StoreError> for ApiError {
    fn from(error: sap_store::StoreError) -> Self {
        Self::Internal(error.to_string())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::BadRequest(message) => (StatusCode::BAD_REQUEST, message),
            Self::Conflict(message) => (StatusCode::CONFLICT, message),
            Self::NotFound(message) => (StatusCode::NOT_FOUND, message),
            Self::Unavailable(message) => (StatusCode::SERVICE_UNAVAILABLE, message),
            Self::Upstream(message) => (StatusCode::BAD_GATEWAY, message),
            Self::Internal(message) => {
                tracing::error!(%message, "API request failed");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal server error".to_owned(),
                )
            }
        };
        (status, Json(json!({"error": message}))).into_response()
    }
}
