//! App-scoped privacy export/deletion API and asynchronous job execution.

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use sap_audio_store::{AudioStoreError, AudioStoreRegistry};
use sap_domain::ResourceOwner;
use sap_store::{NewAdminAudit, PrivacyJobRecord, StorageDeletionSource, Store, StoreError};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{Action, AuthCaller, Caller};

const LINK_TTL_SECONDS: i64 = 900;

#[derive(Serialize, ToSchema)]
pub(crate) struct PrivacyJobCreated {
    pub id: Uuid,
    pub kind: String,
    pub status: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct PrivacyJobInfo {
    pub id: Uuid,
    pub kind: String,
    pub status: String,
    pub attempts: i32,
    #[schema(required = true)]
    pub error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[schema(required = true)]
    pub completed_at: Option<String>,
    #[schema(required = true)]
    pub download_url: Option<String>,
    #[schema(required = true)]
    pub result: Option<Value>,
}

fn job_info(job: &PrivacyJobRecord) -> PrivacyJobInfo {
    PrivacyJobInfo {
        id: job.id,
        kind: job.kind.clone(),
        status: job.status.clone(),
        attempts: job.attempts,
        error: job.error.clone(),
        created_at: job.created_at.clone(),
        updated_at: job.updated_at.clone(),
        completed_at: job.completed_at.clone(),
        download_url: (job.kind == "export" && job.status == "completed")
            .then(|| format!("/v1/privacy/exports/{}/download", job.id)),
        result: (job.kind == "deletion")
            .then(|| job.result.clone())
            .flatten(),
    }
}

fn require_privacy(caller: &Caller) -> Result<ResourceOwner, ApiError> {
    caller.require(Action::PrivacyManage)?;
    let owner = caller.owner()?;
    Ok(owner)
}

fn user_reference(caller: &Caller) -> Result<&str, ApiError> {
    caller
        .user_ref()
        .ok_or_else(|| ApiError::BadRequest("Sap-User-Reference header is required".into()))
}

async fn audit_privacy(
    store: &Store,
    caller: &Caller,
    owner: ResourceOwner,
    action: &str,
    job_id: Uuid,
    kind: &str,
) {
    let _ = store
        .record_admin_audit(&NewAdminAudit {
            actor_principal_id: caller.principal_id,
            actor_key_id: caller.credential_id,
            reported_actor: caller.reported_actor.clone(),
            tenant_id: Some(owner.tenant_id),
            action: action.to_owned(),
            target_type: "privacy_job".into(),
            target_id: job_id.to_string(),
            details: json!({"app_id": owner.app_id.0, "kind": kind}),
        })
        .await;
}

async fn create_job(
    state: &AppState,
    caller: &Caller,
    headers: &HeaderMap,
    kind: &str,
    path: &str,
) -> Result<Response, ApiError> {
    let owner = require_privacy(caller)?;
    let user_ref = user_reference(caller)?.to_owned();
    let key =
        crate::idempotency::key(headers).map_err(|message| ApiError::BadRequest(message.into()))?;
    let fingerprint = crate::idempotency::fingerprint_path(&format!("{path}:{user_ref}"), b"");
    let operation = format!("privacy.{kind}.create");
    crate::idempotency::precheck(
        &state.store,
        owner,
        &operation,
        key.as_deref(),
        &fingerprint,
    )
    .await?;
    let active_deletion = state
        .store
        .active_privacy_deletion(owner, &user_ref)
        .await?;
    if kind == "export" && active_deletion.is_some() {
        return Err(ApiError::Conflict("user deletion is in progress".into()));
    }
    if key.is_none()
        && kind == "deletion"
        && let Some(existing) = active_deletion
    {
        spawn_job(state, existing.id);
        return Ok((
            StatusCode::ACCEPTED,
            Json(PrivacyJobCreated {
                id: existing.id,
                kind: existing.kind,
                status: existing.status,
            }),
        )
            .into_response());
    }
    let Some(key) = key else {
        let job = state
            .store
            .create_privacy_job(owner, kind, &user_ref)
            .await?;
        spawn_job(state, job.id);
        audit_privacy(
            &state.store,
            caller,
            owner,
            &format!("privacy.{kind}.requested"),
            job.id,
            kind,
        )
        .await;
        return Ok((
            StatusCode::ACCEPTED,
            Json(PrivacyJobCreated {
                id: job.id,
                kind: job.kind,
                status: job.status,
            }),
        )
            .into_response());
    };
    let result = state
        .store
        .idempotent(owner, &operation, &key, &fingerprint, |tx| {
            let kind = kind.to_owned();
            let user_ref = user_ref.clone();
            Box::pin(async move {
                let target = sap_store::resolve_app_user_in_tx(tx, owner, &user_ref).await?;
                let job = Store::create_privacy_job_tx(tx, owner, &kind, &user_ref, target).await?;
                let body = serde_json::to_vec(&PrivacyJobCreated {
                    id: job.id,
                    kind: job.kind,
                    status: job.status,
                })
                .map_err(|error| StoreError::InvalidData(error.to_string()))?;
                Ok((StatusCode::ACCEPTED.as_u16(), body))
            })
        })
        .await?;
    if let Ok(created) = serde_json::from_slice::<Value>(&result.body)
        && let Some(id) = created
            .get("id")
            .and_then(Value::as_str)
            .and_then(|value| Uuid::parse_str(value).ok())
    {
        spawn_job(state, id);
        audit_privacy(
            &state.store,
            caller,
            owner,
            &format!("privacy.{kind}.requested"),
            id,
            kind,
        )
        .await;
    }
    crate::idempotency::json_response(result.status, result.body)
}

fn spawn_job(state: &AppState, job_id: Uuid) {
    let store = state.store.clone();
    let audio_stores = state.audio_stores.clone();
    tokio::spawn(async move {
        run_privacy_job(store, audio_stores, job_id, "api-privacy").await;
    });
}

#[utoipa::path(
    post,
    path = "/v1/privacy/exports",
    operation_id = "createPrivacyExport",
    tag = "privacy",
    summary = "Start an asynchronous export for the app's current user reference",
    params(crate::wire::IdempotencyKeyHeader),
    responses((status = 202, description = "Accepted", body = PrivacyJobCreated))
)]
pub(crate) async fn create_export(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    create_job(&state, &caller, &headers, "export", "/v1/privacy/exports").await
}

#[utoipa::path(
    post,
    path = "/v1/privacy/deletions",
    operation_id = "createPrivacyDeletion",
    tag = "privacy",
    summary = "Start an asynchronous deletion for the app's current user reference",
    params(crate::wire::IdempotencyKeyHeader),
    responses((status = 202, description = "Accepted", body = PrivacyJobCreated))
)]
pub(crate) async fn create_deletion(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    create_job(
        &state,
        &caller,
        &headers,
        "deletion",
        "/v1/privacy/deletions",
    )
    .await
}

#[utoipa::path(
    get,
    path = "/v1/privacy/jobs/{job_id}",
    operation_id = "getPrivacyJob",
    tag = "privacy",
    summary = "Get privacy export or deletion job status",
    params(("job_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = PrivacyJobInfo))
)]
pub(crate) async fn get_job(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(job_id): Path<Uuid>,
) -> Result<Json<PrivacyJobInfo>, ApiError> {
    let owner = require_privacy(&caller)?;
    let job = state
        .store
        .get_privacy_job(owner, job_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("privacy job not found".into()))?;
    Ok(Json(job_info(&job)))
}

#[utoipa::path(
    post,
    path = "/v1/privacy/jobs/{job_id}/retry",
    operation_id = "retryPrivacyJob",
    tag = "privacy",
    summary = "Retry a failed privacy job",
    params(("job_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = PrivacyJobInfo))
)]
pub(crate) async fn retry_job(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(job_id): Path<Uuid>,
) -> Result<Json<PrivacyJobInfo>, ApiError> {
    let owner = require_privacy(&caller)?;
    let job = state
        .store
        .retry_privacy_job(owner, job_id)
        .await?
        .ok_or_else(|| ApiError::Conflict("privacy job is not retryable".into()))?;
    spawn_job(&state, job.id);
    Ok(Json(job_info(&job)))
}

#[utoipa::path(
    get,
    path = "/v1/privacy/exports/{job_id}/download",
    operation_id = "downloadPrivacyExport",
    tag = "privacy",
    summary = "Stream a completed privacy export archive",
    params(("job_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = inline(crate::wire::OpenApiDocument), content_type = "application/json"))
)]
pub(crate) async fn download_export(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(job_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    let owner = require_privacy(&caller)?;
    let job = state
        .store
        .get_privacy_job(owner, job_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("privacy job not found".into()))?;
    if job.kind != "export" {
        return Err(ApiError::NotFound("privacy export not found".into()));
    }
    if job.status != "completed" {
        return Err(ApiError::Conflict("privacy export is not ready".into()));
    }
    let result = job
        .result
        .ok_or_else(|| ApiError::NotFound("privacy export archive expired".into()))?;
    let bytes =
        serde_json::to_vec(&result).map_err(|error| ApiError::Internal(error.to_string()))?;
    let chunks: Vec<Result<Bytes, std::io::Error>> = bytes
        .chunks(64 * 1024)
        .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
        .collect();
    let mut response = Response::new(Body::from_stream(futures_util::stream::iter(chunks)));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/json"),
    );
    Ok(response)
}

#[utoipa::path(
    get,
    path = "/v1/privacy/audio/{token}",
    operation_id = "downloadPrivacyAudio",
    tag = "privacy",
    summary = "Download audio through a short-lived privacy export link",
    params(("token" = String, Path)),
    responses((status = 200, description = "Successful response", body = inline(crate::wire::BinaryBody), content_type = "application/octet-stream"))
)]
pub(crate) async fn download_audio(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Result<Response, ApiError> {
    let link = state
        .store
        .resolve_privacy_audio_link(&token)
        .await?
        .ok_or_else(|| ApiError::NotFound("audio link expired or invalid".into()))?;
    let owner = ResourceOwner {
        tenant_id: link.tenant_id,
        app_id: link.app_id,
    };
    let audio = state
        .store
        .get_audio(owner, link.audio_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("audio not available".into()))?;
    if let Some(storage) = state
        .store
        .storage_object_by_key(&audio.destination, &audio.object_key)
        .await?
        && storage.status == "deleted"
    {
        return Err(ApiError::NotFound("audio no longer available".into()));
    }
    let store = state
        .audio_stores
        .get(&audio.destination)
        .ok_or_else(|| ApiError::NotFound("audio destination unavailable".into()))?;
    let mut reader = match store.get(&audio.object_key).await {
        Ok(reader) => reader,
        Err(AudioStoreError::NotFound(_)) => {
            let _ = state
                .store
                .mark_storage_object_missing_by_key(&audio.destination, &audio.object_key)
                .await;
            return Err(ApiError::NotFound("audio no longer available".into()));
        }
        Err(error) => return Err(ApiError::Internal(error.to_string())),
    };
    let bytes = {
        let mut buffer = Vec::new();
        reader
            .read_to_end(&mut buffer)
            .await
            .map_err(|error| ApiError::Internal(error.to_string()))?;
        buffer
    };
    let mut response = Response::new(Body::from(bytes));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        axum::http::HeaderValue::from_str(&audio.media_type)
            .unwrap_or_else(|_| axum::http::HeaderValue::from_static("application/octet-stream")),
    );
    Ok(response)
}

async fn audit_completion(store: &Store, job: &PrivacyJobRecord, status: &str) {
    let actor = store.app_principal(job.app_id).await.ok().flatten();
    let Some(actor) = actor else {
        return;
    };
    let _ = store
        .record_admin_audit(&NewAdminAudit {
            actor_principal_id: actor,
            actor_key_id: None,
            reported_actor: None,
            tenant_id: Some(job.tenant_id),
            action: format!("privacy.{}.{}", job.kind, status),
            target_type: "privacy_job".into(),
            target_id: job.id.to_string(),
            details: json!({
                "app_id": job.app_id.0,
                "kind": job.kind,
                "status": status,
            }),
        })
        .await;
}

async fn execute_privacy_job(
    store: &Store,
    audio_stores: &AudioStoreRegistry,
    job: PrivacyJobRecord,
) -> Result<(Value, bool), String> {
    let owner = ResourceOwner {
        tenant_id: job.tenant_id,
        app_id: job.app_id,
    };
    if job.kind == "export" {
        let user_ref = job
            .user_ref
            .as_deref()
            .ok_or_else(|| "privacy export job has no user reference".to_owned())?;
        let archive = store
            .build_user_export(&job, user_ref, LINK_TTL_SECONDS)
            .await
            .map_err(|error| error.to_string())?;
        return Ok((archive, false));
    }
    if job.kind != "deletion" {
        return Err("unknown privacy job kind".into());
    }
    let Some(user_ref) = job.user_ref.clone() else {
        return Ok((
            json!({"deleted_content_rows": 0, "user_mapping_removed": false}),
            true,
        ));
    };
    let mut summary = Value::Null;
    for attempt in 0..3 {
        let plan = store
            .begin_user_deletion(owner, &user_ref)
            .await
            .map_err(|error| error.to_string())?;
        for object in &plan.storage {
            let destination = audio_stores
                .get(&object.destination)
                .ok_or_else(|| format!("destination '{}' is not configured", object.destination))?;
            match destination.delete(&object.object_key).await {
                Ok(()) => {
                    store
                        .mark_storage_object_deleted(
                            object.id,
                            StorageDeletionSource::PrivacyDeletion,
                            None,
                            None,
                        )
                        .await
                        .map_err(|error| error.to_string())?;
                }
                Err(AudioStoreError::NotFound(_)) => {
                    store
                        .mark_storage_object_missing(object.id)
                        .await
                        .map_err(|error| error.to_string())?;
                }
                Err(error) => return Err(format!("storage delete failed: {error}")),
            }
        }
        for upload in &plan.multipart {
            let Some(destination) = audio_stores.get(&upload.destination) else {
                continue;
            };
            match destination
                .abort_multipart(&upload.object_key, &upload.upload_id)
                .await
            {
                Ok(())
                | Err(AudioStoreError::NotFound(_))
                | Err(AudioStoreError::Unsupported(_)) => {
                    store
                        .finish_multipart_upload(
                            &upload.destination,
                            &upload.object_key,
                            &upload.upload_id,
                            false,
                            None,
                        )
                        .await
                        .map_err(|error| error.to_string())?;
                }
                Err(error) => return Err(format!("multipart abort failed: {error}")),
            }
        }
        match store.finish_user_deletion(owner, &user_ref).await {
            Ok(result) => {
                summary = result;
                break;
            }
            Err(StoreError::Conflict(_)) if attempt < 2 => continue,
            Err(error) => return Err(error.to_string()),
        }
    }
    if summary.is_null() {
        return Err("user deletion did not converge".into());
    }
    Ok((summary, true))
}

/// Claims and executes one specific privacy job.
pub async fn run_privacy_job(
    store: Store,
    audio_stores: AudioStoreRegistry,
    job_id: Uuid,
    worker: &str,
) {
    let Ok(Some(job)) = store.claim_privacy_job_by_id(job_id, worker, 300).await else {
        return;
    };
    execute_claimed(&store, &audio_stores, job).await;
}

async fn execute_claimed(store: &Store, audio_stores: &AudioStoreRegistry, job: PrivacyJobRecord) {
    match execute_privacy_job(store, audio_stores, job.clone()).await {
        Ok((result, clear_user_ref)) => {
            if let Err(error) = store
                .complete_privacy_job(job.id, &result, clear_user_ref)
                .await
            {
                tracing::warn!(%error, job_id = %job.id, "could not complete privacy job");
            }
            audit_completion(store, &job, "completed").await;
        }
        Err(error) => {
            tracing::warn!(%error, job_id = %job.id, kind = %job.kind, "privacy job failed");
            if let Err(store_error) = store.fail_privacy_job(job.id, &error).await {
                tracing::warn!(%store_error, job_id = %job.id, "could not mark privacy job failed");
            }
            audit_completion(store, &job, "failed").await;
        }
    }
}

/// Periodically claims pending or lease-expired privacy jobs.
pub async fn run_privacy_worker(
    store: Store,
    audio_stores: AudioStoreRegistry,
    shutdown: crate::shutdown::Shutdown,
) {
    let mut drain = shutdown.subscribe();
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(5));
    loop {
        tokio::select! {
            () = crate::shutdown::wait_for_drain(&mut drain) => return,
            _ = tick.tick() => {}
        }
        loop {
            let Ok(claimed) = store.claim_next_privacy_job("privacy-worker", 300).await else {
                break;
            };
            let Some(job) = claimed else {
                break;
            };
            execute_claimed(&store, &audio_stores, job).await;
        }
        let _ = store.prune_privacy_audio_links().await;
    }
}
