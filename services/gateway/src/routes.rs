use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Multipart, Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use redis::aio::ConnectionManager;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;

use sap_core::types::{JobId, PREMADE_MODES, TranscriptionRequest};
use sap_queue::messages::PreprocessMessage;
use sap_queue::streams::Q_PREPROCESS;
use sap_redis::job_state::JobState;
use sap_redis::producer::StreamProducer;

use crate::config::GatewayConfig;
use crate::held_connection;

pub struct AppState {
    pub conn: ConnectionManager,
    pub config: GatewayConfig,
}

pub fn create_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/v1/transcriptions", post(create_transcription))
        .route("/v1/transcriptions/:job_id", get(get_transcription_status))
        .layer(TraceLayer::new_for_http())
        .layer(CorsLayer::permissive())
        .with_state(state)
}

async fn health() -> impl IntoResponse {
    (StatusCode::OK, Json(serde_json::json!({ "status": "ok" })))
}

async fn create_transcription(
    State(state): State<Arc<AppState>>,
    mut multipart: Multipart,
) -> impl IntoResponse {
    let mut audio_data: Option<Vec<u8>> = None;
    let mut request_str: Option<String> = None;

    while let Ok(Some(field)) = multipart.next_field().await {
        let Some(name) = field.name() else {
            continue;
        };
        match name {
            "audio" => match field.bytes().await {
                Ok(bytes) => audio_data = Some(bytes.to_vec()),
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({ "error": format!("failed to read audio field: {e}") })),
                    )
                        .into_response();
                }
            },
            "request" => match field.text().await {
                Ok(text) => request_str = Some(text),
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({ "error": format!("failed to read request field: {e}") })),
                    )
                        .into_response();
                }
            },
            _ => {}
        }
    }

    let audio_bytes = match audio_data {
        Some(b) => b,
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "missing 'audio' field" })),
            )
                .into_response();
        }
    };

    let request_str = match request_str {
        Some(s) => s,
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "missing 'request' field" })),
            )
                .into_response();
        }
    };

    let mut request: TranscriptionRequest = match serde_json::from_str(&request_str) {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": format!("invalid request JSON: {e}") })),
            )
                .into_response();
        }
    };

    if let Some(range) = &request.num_speakers {
        let bounds = (range.min, range.max);
        match bounds {
            (None, None) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": "invalid request: num_speakers with no bounds" })),
                )
                    .into_response();
            }
            (Some(min), Some(max)) if min > max => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": format!("invalid request: num_speakers min ({min}) exceeds max ({max})") })),
                )
                    .into_response();
            }
            _ => {}
        }
    }

    if let Some(mode) = &request.mode
        && !PREMADE_MODES.contains(&mode.as_str())
    {
        let accepted = PREMADE_MODES.join(", ");
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": format!("unknown mode: {mode} (accepted modes: {accepted})") })),
        )
            .into_response();
    }

    if let Some(ref webhook_url) = request.webhook_url
        && let Err(e) = sap_core::security::validate_webhook_url(
            webhook_url,
            state.config.allow_private_webhook_urls,
        )
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": format!("invalid webhook_url: {e}") })),
        )
            .into_response();
    }

    let job_id = JobId::new();
    let job_id_str = job_id.to_string();

    let dir_path = format!("{}/{}", state.config.shared_volume_path, job_id_str);
    if let Err(e) = std::fs::create_dir_all(&dir_path) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("failed to create directory: {e}") })),
        )
            .into_response();
    }

    let audio_path = format!("{dir_path}/original.wav");
    if let Err(e) = std::fs::write(&audio_path, &audio_bytes) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("failed to save audio: {e}") })),
        )
            .into_response();
    }

    request.audio_path = audio_path.clone();

    let mut job_state = JobState::new(state.conn.clone());
    if let Err(e) = job_state.set_status(&job_id_str, "pending").await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("redis error: {e}") })),
        )
            .into_response();
    }
    if let Err(e) = job_state.set_created_at(&job_id_str, Utc::now()).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("redis error: {e}") })),
        )
            .into_response();
    }
    if let Err(e) = job_state.set_request_json(&job_id_str, &request).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("redis error: {e}") })),
        )
            .into_response();
    }
    if let Some(ref url) = request.webhook_url
        && let Err(e) = job_state.set_webhook_url(&job_id_str, url).await
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("redis error: {e}") })),
        )
            .into_response();
    }

    if state.config.max_http_wait_seconds == 0 {
        let mut producer = StreamProducer::new(state.conn.clone());
        let msg = PreprocessMessage { job_id, audio_path };
        if let Err(e) = producer.enqueue(Q_PREPROCESS, &msg).await {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("failed to enqueue job: {e}") })),
            )
                .into_response();
        }
        return (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({
                "job_id": job_id_str,
                "status": "pending"
            })),
        )
            .into_response();
    }

    let timeout = Duration::from_secs(state.config.max_http_wait_seconds);

    let producer_conn = state.conn.clone();
    let redis_url = state.config.redis_url.clone();
    let msg = PreprocessMessage { job_id, audio_path };

    let enqueue_fn = async move {
        let mut producer = StreamProducer::new(producer_conn);
        producer.enqueue(Q_PREPROCESS, &msg).await?;
        Ok(())
    };

    match held_connection::subscribe_then_wait(&redis_url, &job_id_str, enqueue_fn, timeout).await {
        Ok(Some(result)) => (
            StatusCode::OK,
            Json(serde_json::to_value(result).expect("serialize TranscriptResult")),
        )
            .into_response(),
        _ => (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({
                "job_id": job_id_str,
                "status": "pending"
            })),
        )
            .into_response(),
    }
}

async fn get_transcription_status(
    State(state): State<Arc<AppState>>,
    Path(job_id_str): Path<String>,
) -> impl IntoResponse {
    let mut job_state = JobState::new(state.conn.clone());

    match job_state.get_result(&job_id_str).await {
        Ok(Some(result)) => {
            return (
                StatusCode::OK,
                Json(serde_json::to_value(result).expect("serialize TranscriptResult")),
            )
                .into_response();
        }
        Ok(None) => {}
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("redis error: {e}") })),
            )
                .into_response();
        }
    }

    match job_state.get_status(&job_id_str).await {
        Ok(Some(status)) => (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({
                "job_id": job_id_str,
                "status": status
            })),
        )
            .into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "job not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("redis error: {e}") })),
        )
            .into_response(),
    }
}
