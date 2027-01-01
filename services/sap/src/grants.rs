//! Delegated recording grants and live-ticket endpoints.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use sap_domain::{RecordingId, RecordingSource, ResourceKind, ResourceOwner};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{
    Action, AuthCaller, Caller, Role, generate_api_key, hash_credential, valid_scope,
};

const DEFAULT_GRANT_TTL_SECONDS: i64 = 3600;
const MAX_GRANT_TTL_SECONDS: i64 = 86_400;
const MIN_GRANT_TTL_SECONDS: i64 = 60;
const TICKET_TTL_SECONDS: i64 = 90;

/// Parameters for issuing a delegated resource grant.
#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewGrant {
    /// App-local user reference.
    #[schema(min_length = 1, max_length = 512)]
    pub user_ref: String,
    /// Optional grant role; defaults to member.
    #[serde(default)]
    #[schema(inline, nullable = false)]
    pub role: Option<crate::wire::GrantRole>,
    /// Optional scopes; defaults depend on the resource.
    #[serde(default)]
    #[schema(nullable = false)]
    pub scopes: Option<Vec<String>>,
    /// Optional lifetime in seconds, clamped to one minute through one day.
    #[serde(default)]
    #[schema(nullable = false)]
    pub ttl_seconds: Option<i64>,
}

/// A validated grant ready to insert after its resource exists.
#[derive(Clone)]
pub(crate) struct PreparedGrant {
    pub(crate) id: Uuid,
    pub(crate) token: String,
    pub(crate) secret_hash: Vec<u8>,
    pub(crate) owner: ResourceOwner,
    pub(crate) user_ref: String,
    pub(crate) role: String,
    pub(crate) scopes: Vec<String>,
    pub(crate) ttl_seconds: i64,
}

impl PreparedGrant {
    /// Returns the billing user reference bound to the future grant.
    pub(crate) fn user_ref(&self) -> &str {
        &self.user_ref
    }
}

/// Validates a recording grant request before reserving or creating resources.
pub(crate) fn prepare_recording_grant(
    caller: &Caller,
    source: RecordingSource,
    request: &NewGrant,
) -> Result<PreparedGrant, ApiError> {
    let (action, defaults): (Action, &[&str]) = match source {
        RecordingSource::Live => (Action::LiveUse, &["jobs:read", "live:use", "audio:write"]),
        RecordingSource::Upload => (Action::AudioWrite, &["jobs:read", "audio:write"]),
    };
    prepare_grant(caller, action, defaults, request)
}

/// Inserts a prepared recording grant after the recording exists.
pub(crate) async fn insert_recording_grant(
    state: &AppState,
    prepared: PreparedGrant,
    recording_id: RecordingId,
) -> Result<(Uuid, String), ApiError> {
    insert_prepared_grant(state, prepared, ResourceKind::Recording, recording_id.0).await
}

/// Validates a conversation grant request before reserving or creating resources.
pub(crate) fn prepare_conversation_grant(
    caller: &Caller,
    request: &NewGrant,
) -> Result<PreparedGrant, ApiError> {
    prepare_grant(
        caller,
        Action::ConversationUse,
        &["jobs:read", "live:use", "conversation:use", "tts:use"],
        request,
    )
}

/// Inserts a prepared conversation grant after the conversation exists.
pub(crate) async fn insert_conversation_grant(
    state: &AppState,
    prepared: PreparedGrant,
    conversation_id: Uuid,
) -> Result<(Uuid, String), ApiError> {
    insert_prepared_grant(state, prepared, ResourceKind::Conversation, conversation_id).await
}

/// Validates a speaker grant request before creating the speaker.
pub(crate) fn prepare_speaker_grant(
    caller: &Caller,
    request: &NewGrant,
) -> Result<PreparedGrant, ApiError> {
    prepare_grant(caller, Action::SnippetsWrite, &["snippets:write"], request)
}

/// Inserts a prepared speaker grant after the speaker exists.
pub(crate) async fn insert_speaker_grant(
    state: &AppState,
    prepared: PreparedGrant,
    speaker_id: Uuid,
) -> Result<(Uuid, String), ApiError> {
    insert_prepared_grant(state, prepared, ResourceKind::Speaker, speaker_id).await
}

pub(crate) async fn issue_speaker_grant(
    state: &AppState,
    caller: &Caller,
    speaker_id: Uuid,
    request: &NewGrant,
) -> Result<(Uuid, String), ApiError> {
    let prepared = prepare_speaker_grant(caller, request)?;
    insert_speaker_grant(state, prepared, speaker_id).await
}

/// Validates a TTS grant request before creating the TTS request.
pub(crate) fn prepare_tts_grant(
    caller: &Caller,
    request: &NewGrant,
) -> Result<PreparedGrant, ApiError> {
    prepare_grant(caller, Action::TtsUse, &["tts:use"], request)
}

/// Inserts a prepared TTS grant after the TTS request exists.
pub(crate) async fn insert_tts_grant(
    state: &AppState,
    prepared: PreparedGrant,
    request_id: Uuid,
) -> Result<(Uuid, String), ApiError> {
    insert_prepared_grant(state, prepared, ResourceKind::TtsRequest, request_id).await
}

fn prepare_grant(
    caller: &Caller,
    action: Action,
    default_scopes: &[&str],
    request: &NewGrant,
) -> Result<PreparedGrant, ApiError> {
    caller.require(action)?;
    if caller.role == Role::Viewer {
        return Err(ApiError::Forbidden);
    }
    let owner = caller.owner()?;
    if request.user_ref.trim().is_empty() || request.user_ref.chars().count() > 512 {
        return Err(ApiError::BadRequest(
            "user_ref must contain 1 to 512 characters".into(),
        ));
    }
    let role = request
        .role
        .unwrap_or(crate::wire::GrantRole::Member)
        .as_str();
    if !matches!(role, "member" | "viewer") {
        return Err(ApiError::BadRequest(
            "grant role must be member or viewer".into(),
        ));
    }
    let scopes = match &request.scopes {
        Some(scopes) => scopes.clone(),
        None if role == "viewer" => Vec::new(),
        None => default_scopes
            .iter()
            .filter(|scope| caller.scopes.contains(**scope))
            .map(|scope| (*scope).to_owned())
            .collect(),
    };
    if scopes.iter().any(|scope| !valid_scope(scope)) {
        return Err(ApiError::BadRequest("unknown grant scope".into()));
    }
    if role == "viewer" && !scopes.is_empty() {
        return Err(ApiError::BadRequest(
            "viewer grants do not take scopes".into(),
        ));
    }
    if scopes.iter().any(|scope| !caller.scopes.contains(scope)) {
        return Err(ApiError::BadRequest(
            "grant scopes must be held by the issuing app key".into(),
        ));
    }
    let ttl_seconds = request
        .ttl_seconds
        .unwrap_or(DEFAULT_GRANT_TTL_SECONDS)
        .clamp(MIN_GRANT_TTL_SECONDS, MAX_GRANT_TTL_SECONDS);
    let token = generate_api_key("sapg_");
    let secret_hash = hash_credential(&token);
    Ok(PreparedGrant {
        id: Uuid::now_v7(),
        token,
        secret_hash,
        owner,
        user_ref: request.user_ref.clone(),
        role: role.to_owned(),
        scopes,
        ttl_seconds,
    })
}

async fn insert_prepared_grant(
    state: &AppState,
    prepared: PreparedGrant,
    resource_kind: ResourceKind,
    resource_id: Uuid,
) -> Result<(Uuid, String), ApiError> {
    let created = state
        .store
        .create_resource_grant(
            prepared.id,
            prepared.owner,
            resource_kind,
            resource_id,
            &prepared.user_ref,
            &prepared.role,
            &prepared.scopes,
            &prepared.secret_hash,
            prepared.ttl_seconds,
        )
        .await?;
    if !created {
        return Err(ApiError::NotFound("resource not found".into()));
    }
    Ok((prepared.id, prepared.token))
}

/// Revokes one grant belonging to the caller's app.
#[utoipa::path(
    delete,
    path = "/v1/grants/{grant_id}",
    operation_id = "revokeGrant",
    tag = "grants",
    summary = "Revoke a resource grant",
    params(("grant_id" = Uuid, Path), crate::wire::IdempotencyKeyHeader),
    responses((status = 200, description = "Successful response", body = crate::wire::RevokedGrant))
)]
pub(crate) async fn revoke_grant(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(grant_id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    caller.require(Action::GrantsManage)?;
    if caller.role == Role::Viewer {
        return Err(ApiError::Forbidden);
    }
    let owner = caller.owner()?;
    let key = crate::idempotency::key(&headers)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let fingerprint = crate::idempotency::fingerprint_path(&format!("/v1/grants/{grant_id}"), b"");
    crate::idempotency::precheck(
        &state.store,
        owner,
        "grants.revoke",
        key.as_deref(),
        &fingerprint,
    )
    .await?;
    let Some(key) = key else {
        let revoked = state.store.revoke_resource_grant(owner, grant_id).await?;
        if !revoked {
            return Err(ApiError::NotFound("grant not found".into()));
        }
        return Ok(Json(json!({"revoked": true})).into_response());
    };
    let result = state
        .store
        .idempotent(owner, "grants.revoke", &key, &fingerprint, |tx| {
            Box::pin(async move {
                if !sap_store::revoke_resource_grant_tx(tx, owner, grant_id).await? {
                    return Err(sap_store::StoreError::NotFound("grant not found".into()));
                }
                let body = serde_json::to_vec(&json!({"revoked": true}))
                    .map_err(|error| sap_store::StoreError::InvalidData(error.to_string()))?;
                Ok((StatusCode::OK.as_u16(), body))
            })
        })
        .await?;
    crate::idempotency::json_response(result.status, result.body)
}

use crate::wire::{ConversationTicketOperation, CreateLiveTicket, RecordingTicketOperation};

/// Issues a single-use ticket for a WebSocket connection.
#[utoipa::path(
    post,
    path = "/v1/live-tickets",
    operation_id = "createLiveTicket",
    tag = "grants",
    summary = "Create a short-lived recording capability ticket",
    params(crate::wire::IdempotencyKeyHeader),
    request_body = CreateLiveTicket,
    responses((status = 200, description = "Successful response", body = crate::wire::LiveTicket))
)]
pub(crate) async fn create_live_ticket(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    headers: HeaderMap,
    body: bytes::Bytes,
) -> Result<Response, ApiError> {
    let owner = caller.owner()?;
    let key = crate::idempotency::key(&headers)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let fingerprint = crate::idempotency::fingerprint(&body);
    crate::idempotency::precheck(
        &state.store,
        owner,
        "live_tickets.create",
        key.as_deref(),
        &fingerprint,
    )
    .await?;
    let request: CreateLiveTicket = crate::idempotency::parse_json(&headers, &body)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let (action, path, operation, resource_kind, resource_id, requested_user_ref) = match request {
        CreateLiveTicket::Recording {
            resource_id,
            operation,
            user_ref,
        } => {
            let record = state
                .store
                .get_recording(owner, RecordingId(resource_id))
                .await?
                .ok_or_else(|| ApiError::NotFound("recording not found".into()))?;
            let operation = match operation {
                RecordingTicketOperation::Stream => "stream",
                RecordingTicketOperation::Events => "events",
                RecordingTicketOperation::Upload => "upload",
                RecordingTicketOperation::Download => "download",
            };
            let action =
                crate::recording_credentials::recording_operation_action(record.source, operation);
            let path = match operation {
                "stream" => format!("/v1/recordings/{resource_id}/stream"),
                "events" => format!("/v1/recordings/{resource_id}/events/stream"),
                "upload" => format!("/v1/recordings/{resource_id}/chunks"),
                "download" => format!("/v1/recordings/{resource_id}/audio"),
                _ => return Err(ApiError::BadRequest("unknown operation".into())),
            };
            (
                action,
                path,
                operation,
                ResourceKind::Recording,
                resource_id,
                user_ref,
            )
        }
        CreateLiveTicket::Conversation {
            resource_id,
            operation: ConversationTicketOperation::Stream,
            user_ref,
        } => {
            let conversation_id = sap_domain::ConversationId(resource_id);
            if state
                .store
                .get_conversation(owner, conversation_id)
                .await?
                .is_none()
            {
                return Err(ApiError::NotFound("conversation not found".into()));
            }
            (
                Action::ConversationUse,
                format!("/v1/conversations/{resource_id}/stream"),
                "stream",
                ResourceKind::Conversation,
                resource_id,
                user_ref,
            )
        }
    };
    if let Some(user_ref) = &requested_user_ref
        && (user_ref.trim().is_empty() || user_ref.chars().count() > 512)
    {
        return Err(ApiError::BadRequest(
            "user_ref must contain 1 to 512 characters".into(),
        ));
    }
    let bound_user_ref = match (&requested_user_ref, caller.user_ref()) {
        (Some(requested), Some(current)) if requested != current => {
            return Err(ApiError::BadRequest(
                "user_ref does not match the request user reference".into(),
            ));
        }
        (Some(requested), _) => Some(requested.clone()),
        (None, current) => current.map(str::to_owned),
    };
    if caller.grant().is_some() {
        caller.require_resource(action, resource_kind, resource_id)?;
    } else {
        caller.require(action)?;
    }
    let origin = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let ticket = generate_api_key("sapt_");
    let ticket_hash = hash_credential(&ticket);
    let id = Uuid::now_v7();
    let response = json!({
        "ticket": ticket,
        "url": path,
        "operation": operation,
        "expires_in_seconds": TICKET_TTL_SECONDS,
    });
    let Some(key) = key else {
        let created = if let Some(grant) = caller.grant() {
            state
                .store
                .issue_live_ticket(
                    id,
                    &ticket_hash,
                    owner,
                    grant.id,
                    resource_kind,
                    resource_id,
                    operation,
                    origin.as_deref(),
                    TICKET_TTL_SECONDS,
                )
                .await?
        } else {
            let scopes: Vec<String> = caller.scopes.iter().cloned().collect();
            state
                .store
                .issue_principal_live_ticket(
                    id,
                    &ticket_hash,
                    owner,
                    caller.principal_id,
                    resource_kind,
                    resource_id,
                    operation,
                    origin.as_deref(),
                    caller.role.as_str(),
                    &scopes,
                    if caller.grant().is_some() {
                        None
                    } else {
                        bound_user_ref.as_deref()
                    },
                    TICKET_TTL_SECONDS,
                )
                .await?
        };
        if !created {
            return Err(ApiError::Forbidden);
        }
        return Ok(Json(response).into_response());
    };
    let grant = caller.grant().cloned();
    let principal_id = caller.principal_id;
    let role = caller.role.as_str().to_owned();
    let scopes: Vec<String> = caller.scopes.iter().cloned().collect();
    let operation = operation.to_owned();
    let ticket_user_ref = if grant.is_some() {
        None
    } else {
        bound_user_ref
    };
    let result = state
        .store
        .idempotent(owner, "live_tickets.create", &key, &fingerprint, |tx| {
            Box::pin(async move {
                let created = if let Some(grant) = &grant {
                    sap_store::issue_live_ticket_tx(
                        tx,
                        id,
                        &ticket_hash,
                        owner,
                        grant.id,
                        resource_kind,
                        resource_id,
                        &operation,
                        origin.as_deref(),
                        TICKET_TTL_SECONDS,
                    )
                    .await?
                } else {
                    sap_store::issue_principal_live_ticket_tx(
                        tx,
                        id,
                        &ticket_hash,
                        owner,
                        principal_id,
                        resource_kind,
                        resource_id,
                        &operation,
                        origin.as_deref(),
                        &role,
                        &scopes,
                        ticket_user_ref.as_deref(),
                        TICKET_TTL_SECONDS,
                    )
                    .await?
                };
                if !created {
                    return Err(sap_store::StoreError::Forbidden(
                        "resource is no longer available".into(),
                    ));
                }
                let body = serde_json::to_vec(&response)
                    .map_err(|error| sap_store::StoreError::InvalidData(error.to_string()))?;
                Ok((StatusCode::OK.as_u16(), body))
            })
        })
        .await?;
    crate::idempotency::json_response(result.status, result.body)
}
