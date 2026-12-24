//! Delegated recording grants and live-ticket endpoints.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use sap_domain::{RecordingId, RecordingSource, ResourceKind};
use serde::Deserialize;
use serde_json::{Value, json};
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
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct NewGrant {
    /// App-local user reference.
    pub user_ref: String,
    /// Optional grant role; defaults to member.
    #[serde(default)]
    pub role: Option<String>,
    /// Optional scopes; defaults depend on the resource.
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
    /// Optional lifetime in seconds, clamped to one minute through one day.
    #[serde(default)]
    pub ttl_seconds: Option<i64>,
}

/// Issues a recording grant for a recording owned by the caller's app.
pub(crate) async fn issue_recording_grant(
    state: &AppState,
    caller: &Caller,
    recording_id: RecordingId,
    source: RecordingSource,
    request: &NewGrant,
) -> Result<(Uuid, String), ApiError> {
    let (action, defaults): (Action, &[&str]) = match source {
        RecordingSource::Live => (Action::LiveUse, &["jobs:read", "live:use", "audio:write"]),
        RecordingSource::Upload => (Action::AudioWrite, &["jobs:read", "audio:write"]),
    };
    issue_grant(
        state,
        caller,
        ResourceKind::Recording,
        recording_id.0,
        action,
        defaults,
        request,
    )
    .await
}

pub(crate) async fn issue_conversation_grant(
    state: &AppState,
    caller: &Caller,
    conversation_id: Uuid,
    request: &NewGrant,
) -> Result<(Uuid, String), ApiError> {
    issue_grant(
        state,
        caller,
        ResourceKind::Conversation,
        conversation_id,
        Action::ConversationUse,
        &["jobs:read", "live:use", "conversation:use", "tts:use"],
        request,
    )
    .await
}

pub(crate) async fn issue_speaker_grant(
    state: &AppState,
    caller: &Caller,
    speaker_id: Uuid,
    request: &NewGrant,
) -> Result<(Uuid, String), ApiError> {
    issue_grant(
        state,
        caller,
        ResourceKind::Speaker,
        speaker_id,
        Action::SnippetsWrite,
        &["snippets:write"],
        request,
    )
    .await
}

pub(crate) async fn issue_tts_grant(
    state: &AppState,
    caller: &Caller,
    request_id: Uuid,
    request: &NewGrant,
) -> Result<(Uuid, String), ApiError> {
    issue_grant(
        state,
        caller,
        ResourceKind::TtsRequest,
        request_id,
        Action::TtsUse,
        &["tts:use"],
        request,
    )
    .await
}

async fn issue_grant(
    state: &AppState,
    caller: &Caller,
    resource_kind: ResourceKind,
    resource_id: Uuid,
    action: Action,
    default_scopes: &[&str],
    request: &NewGrant,
) -> Result<(Uuid, String), ApiError> {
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
    let role = request.role.as_deref().unwrap_or("member");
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
    let ttl = request
        .ttl_seconds
        .unwrap_or(DEFAULT_GRANT_TTL_SECONDS)
        .clamp(MIN_GRANT_TTL_SECONDS, MAX_GRANT_TTL_SECONDS);
    let secret = generate_api_key("sapg_");
    let grant_id = Uuid::new_v4();
    let created = state
        .store
        .create_resource_grant(
            grant_id,
            owner,
            resource_kind,
            resource_id,
            &request.user_ref,
            role,
            &scopes,
            &hash_credential(&secret),
            ttl,
        )
        .await?;
    if !created {
        return Err(ApiError::NotFound("resource not found".into()));
    }
    Ok((grant_id, secret))
}

/// Revokes one grant belonging to the caller's app.
pub(crate) async fn revoke_grant(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(grant_id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    caller.require(Action::JobsRead)?;
    if caller.role == Role::Viewer {
        return Err(ApiError::Forbidden);
    }
    let owner = caller.owner()?;
    let revoked = state.store.revoke_resource_grant(owner, grant_id).await?;
    if !revoked {
        return Err(ApiError::NotFound("grant not found".into()));
    }
    Ok(Json(json!({"revoked": true})))
}

#[derive(Deserialize)]
pub(crate) struct CreateTicket {
    resource_kind: ResourceKind,
    resource_id: Uuid,
    operation: String,
}

/// Issues a single-use ticket for a WebSocket connection.
pub(crate) async fn create_live_ticket(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    headers: HeaderMap,
    Json(request): Json<CreateTicket>,
) -> Result<Json<Value>, ApiError> {
    let grant = caller.grant().ok_or(ApiError::Forbidden)?.clone();
    if request.operation != "stream" {
        return Err(ApiError::BadRequest(
            "only stream tickets are supported".into(),
        ));
    }
    let owner = caller.owner()?;
    let path = match request.resource_kind {
        ResourceKind::Recording => {
            let record = state
                .store
                .get_recording(owner, RecordingId(request.resource_id))
                .await?
                .ok_or_else(|| ApiError::NotFound("recording not found".into()))?;
            caller.require_resource(
                match record.source {
                    RecordingSource::Live => Action::LiveUse,
                    RecordingSource::Upload => Action::AudioWrite,
                },
                ResourceKind::Recording,
                request.resource_id,
            )?;
            format!("/v1/recordings/{}/stream", request.resource_id)
        }
        ResourceKind::Conversation => {
            let conversation_id = sap_domain::ConversationId(request.resource_id);
            if state
                .store
                .get_conversation(owner, conversation_id)
                .await?
                .is_none()
            {
                return Err(ApiError::NotFound("conversation not found".into()));
            }
            caller.require_resource(
                Action::ConversationUse,
                ResourceKind::Conversation,
                request.resource_id,
            )?;
            format!("/v1/conversations/{}/stream", request.resource_id)
        }
        _ => {
            return Err(ApiError::BadRequest("unsupported ticket resource".into()));
        }
    };
    let origin = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let ticket = generate_api_key("sapt_");
    let id = Uuid::new_v4();
    let created = state
        .store
        .issue_live_ticket(
            id,
            &hash_credential(&ticket),
            owner,
            grant.id,
            request.resource_kind,
            request.resource_id,
            "stream",
            origin.as_deref(),
            TICKET_TTL_SECONDS,
        )
        .await?;
    if !created {
        return Err(ApiError::Forbidden);
    }
    let url = format!("{path}?ticket={ticket}");
    Ok(Json(json!({
        "ticket": ticket,
        "url": url,
        "expires_in_seconds": TICKET_TTL_SECONDS,
    })))
}
