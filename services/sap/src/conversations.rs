use std::collections::HashMap;
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use sap_domain::{ConversationId, DraftMode, ResourceKind, ResourceOwner, TurnId};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::agent::{AgentService, SentenceAccumulator};
use crate::api::{ApiError, AppState};
use crate::auth::{Action, AuthCaller, Caller};
use crate::forward::LiveSocket as _;
use crate::tts::TtsError;

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateConversation {
    #[serde(default)]
    #[schema(nullable = false)]
    destination: Option<String>,
    #[serde(default = "default_media_type")]
    media_type: String,
    #[serde(default)]
    #[schema(value_type = crate::wire::TranscribePolicy)]
    policy: Value,
    #[serde(default)]
    #[schema(value_type = Option<crate::wire::RollingCorrectionConfig>)]
    rolling_correction: Option<Value>,
    #[serde(default)]
    #[schema(nullable = false)]
    voice: Option<String>,
    #[serde(default)]
    #[schema(nullable = false)]
    language: Option<String>,
    #[serde(default)]
    wake_phrases: Vec<String>,
    #[serde(default)]
    #[schema(nullable = false)]
    end_of_thought_silence_ms: Option<u64>,
    #[serde(default)]
    #[schema(nullable = false)]
    wake_phrase_tolerance: Option<f64>,
    #[serde(default)]
    #[schema(nullable = false)]
    wake_backend: Option<String>,
    #[serde(default)]
    grant: Option<crate::grants::NewGrant>,
}

fn default_media_type() -> String {
    "audio/webm".into()
}

#[utoipa::path(
    post,
    path = "/v1/conversations",
    operation_id = "createConversation",
    tag = "conversations",
    summary = "Create a conversation",
    params(crate::wire::IdempotencyKeyHeader),
    request_body = CreateConversation,
    responses((status = 200, description = "Successful response", body = crate::wire::CreatedConversation))
)]
pub(crate) async fn create_conversation(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    caller.require(Action::ConversationUse)?;
    let owner = caller.owner()?;
    let key = crate::idempotency::key(&headers)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let fingerprint = crate::idempotency::fingerprint(&body);
    crate::idempotency::precheck(
        &state.store,
        owner,
        "conversations.create",
        key.as_deref(),
        &fingerprint,
    )
    .await?;
    let request: CreateConversation = crate::idempotency::parse_json(&headers, &body)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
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
    let mut policy = crate::rolling::normalize_policy(
        request.policy.clone(),
        request.rolling_correction.clone(),
    )
    .map_err(ApiError::BadRequest)?;
    sap_processing::normalize_policy_json(&mut policy).map_err(ApiError::BadRequest)?;
    let requirements = crate::compliance::resolve_policy(&state, &caller, &mut policy).await?;
    crate::speaker_sources::validate_policy(&state, owner, &mut policy, &requirements).await?;
    crate::compliance::validate_backends(&state, caller.tenant_id, &requirements).await?;
    let config = json!({
        "voice": &request.voice,
        "language": &request.language,
        "wake_phrases": &request.wake_phrases,
        "end_of_thought_silence_ms": request.end_of_thought_silence_ms.unwrap_or(1000),
        "wake_phrase_tolerance": request.wake_phrase_tolerance.unwrap_or(0.3),
        "wake_backend": request.wake_backend.clone().unwrap_or_else(|| "text".into()),
    });
    let prepared_grant = request
        .grant
        .as_ref()
        .map(|grant| crate::grants::prepare_conversation_grant(&caller, grant))
        .transpose()?;
    let grant_user_ref = prepared_grant
        .as_ref()
        .map(|grant| grant.user_ref.clone())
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
    let expected_live_cost = crate::spend::expected_live_cost(&state, owner.tenant_id).await;
    let Some(key) = key else {
        let reservation = crate::quotas::Reservation::create_with_cost(
            &state,
            owner,
            grant_user_ref.as_deref(),
            "concurrent_live_sessions",
            1,
            86_400,
            expected_live_cost,
        )
        .await?;
        let (session_id, id) = match state
            .store
            .create_session_with_conversation(
                owner,
                &destination,
                &request.media_type,
                policy.clone(),
                config.clone(),
            )
            .await
        {
            Ok(created) => created,
            Err(error) => return Err(error.into()),
        };
        for record in &mut audit_records {
            record.session_id = Some(session_id);
        }
        if let Err(error) = crate::audit::append_session_audit(&state, owner, &audit_records).await
        {
            let _ = state.store.delete_conversation(owner, id).await;
            return Err(error);
        }
        if let Err(error) = state
            .store
            .set_session_quota_reservation(owner, session_id, reservation.id())
            .await
        {
            let _ = state.store.delete_conversation(owner, id).await;
            return Err(error.into());
        }
        let _ = reservation.disarm();
        if let Some(user_ref) = grant_user_ref.as_deref()
            && let Err(error) = state
                .store
                .set_session_user_ref(owner, session_id, user_ref)
                .await
        {
            let _ = state.store.delete_conversation(owner, id).await;
            return Err(error.into());
        }
        let mut response = json!({
            "id": id,
            "session_id": session_id,
            "stream_url": format!("/v1/conversations/{id}/stream"),
            "session_stream_url": format!("/v1/sessions/{session_id}/stream"),
            "stop_url": format!("/v1/conversations/{id}/stop"),
        });
        if let (Some(prepared), Some(request_grant)) = (prepared_grant, &request.grant) {
            match crate::grants::insert_conversation_grant(&state, prepared, id.0).await {
                Ok((grant_id, token)) => {
                    response["grant"] = json!({
                        "id": grant_id,
                        "token": token,
                        "user_ref": request_grant.user_ref,
                    });
                }
                Err(error) => {
                    let _ = state.store.delete_conversation(owner, id).await;
                    return Err(error);
                }
            }
        }
        return Ok(Json(response).into_response());
    };
    let session_id = sap_domain::SessionId::new();
    let id = ConversationId::new();
    let media_type = request.media_type.clone();
    let reservation_id = Uuid::now_v7();
    for record in &mut audit_records {
        record.session_id = Some(session_id);
    }
    let sinks = state.audit.sink_names();
    let result = state
        .store
        .idempotent(owner, "conversations.create", &key, &fingerprint, |tx| {
            let destination = destination.clone();
            let policy = policy.clone();
            let config = config.clone();
            let audit_records = audit_records.clone();
            let sinks = sinks.clone();
            let grant_user_ref = grant_user_ref.clone();
            Box::pin(async move {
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
                sap_store::create_session_tx(
                    tx,
                    owner,
                    session_id,
                    &destination,
                    DraftMode::Server,
                    &media_type,
                    policy,
                    &[],
                )
                .await?;
                if let Some(user_ref) = grant_user_ref.as_deref() {
                    sap_store::set_session_user_ref_tx(tx, owner, session_id, user_ref).await?;
                }
                sap_store::append_model_audit_tx(tx, owner, &audit_records, &sinks).await?;
                sap_store::set_session_quota_reservation_tx(tx, owner, session_id, reservation_id)
                    .await?;
                sap_store::create_conversation_tx(tx, owner, id, session_id, config).await?;
                let mut response = json!({
                    "id": id,
                    "session_id": session_id,
                    "stream_url": format!("/v1/conversations/{id}/stream"),
                    "session_stream_url": format!("/v1/sessions/{session_id}/stream"),
                    "stop_url": format!("/v1/conversations/{id}/stop"),
                });
                if let Some(grant) = &prepared_grant {
                    let created = sap_store::create_resource_grant_tx(
                        tx,
                        grant.id,
                        grant.owner,
                        ResourceKind::Conversation,
                        id.0,
                        &grant.user_ref,
                        &grant.role,
                        &grant.scopes,
                        &grant.secret_hash,
                        grant.ttl_seconds,
                    )
                    .await?;
                    if !created {
                        return Err(sap_store::StoreError::NotFound(
                            "conversation not found".into(),
                        ));
                    }
                    sap_store::set_session_user_ref_tx(tx, owner, session_id, &grant.user_ref)
                        .await?;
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
        .await?;
    crate::idempotency::json_response(result.status, result.body)
}

#[utoipa::path(
    post,
    path = "/v1/conversations/{conversation_id}/grants",
    operation_id = "createConversationGrant",
    tag = "grants",
    summary = "Create a conversation grant",
    params(("conversation_id" = Uuid, Path), crate::wire::IdempotencyKeyHeader),
    request_body = crate::grants::NewGrant,
    responses((status = 200, description = "Successful response", body = crate::wire::CreatedGrant))
)]
pub(crate) async fn create_conversation_grant(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(conversation_id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    if caller.grant().is_some() {
        return Err(ApiError::Forbidden);
    }
    let key = crate::idempotency::key(&headers)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let fingerprint = crate::idempotency::fingerprint_path(
        &format!("/v1/conversations/{conversation_id}/grants"),
        &body,
    );
    let owner = caller.owner()?;
    crate::idempotency::precheck(
        &state.store,
        owner,
        "conversations.grants.create",
        key.as_deref(),
        &fingerprint,
    )
    .await?;
    let request: crate::grants::NewGrant = crate::idempotency::parse_json(&headers, &body)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let prepared = crate::grants::prepare_conversation_grant(&caller, &request)?;
    let id = ConversationId(conversation_id);
    let conversation = state
        .store
        .get_conversation(owner, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("conversation not found".into()))?;
    state
        .store
        .set_session_user_ref(owner, conversation.session_id, &request.user_ref)
        .await?;
    let Some(key) = key else {
        let (grant_id, token) =
            crate::grants::insert_conversation_grant(&state, prepared, conversation_id).await?;
        return Ok(Json(json!({
            "id": grant_id,
            "token": token,
            "user_ref": request.user_ref,
        }))
        .into_response());
    };
    let result = state
        .store
        .idempotent(
            owner,
            "conversations.grants.create",
            &key,
            &fingerprint,
            |tx| {
                Box::pin(async move {
                    let created = sap_store::create_resource_grant_tx(
                        tx,
                        prepared.id,
                        prepared.owner,
                        ResourceKind::Conversation,
                        conversation_id,
                        &prepared.user_ref,
                        &prepared.role,
                        &prepared.scopes,
                        &prepared.secret_hash,
                        prepared.ttl_seconds,
                    )
                    .await?;
                    if !created {
                        return Err(sap_store::StoreError::NotFound(
                            "conversation not found".into(),
                        ));
                    }
                    sap_store::set_session_user_ref_tx(
                        tx,
                        owner,
                        conversation.session_id,
                        &prepared.user_ref,
                    )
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

#[utoipa::path(
    get,
    path = "/v1/conversations/{conversation_id}",
    operation_id = "getConversation",
    tag = "conversations",
    summary = "Get a conversation",
    params(("conversation_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = crate::wire::Conversation))
)]
pub(crate) async fn get_conversation(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(conversation_id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    caller.require_resource(
        Action::ConversationRead,
        ResourceKind::Conversation,
        conversation_id,
    )?;
    let owner = caller.owner()?;
    let record = state
        .store
        .get_conversation(owner, ConversationId(conversation_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("conversation not found".into()))?;
    Ok(Json(json!({
        "id": record.id,
        "session_id": record.session_id,
        "state": record.state,
        "config": record.config,
    })))
}

#[utoipa::path(
    post,
    path = "/v1/conversations/{conversation_id}/stop",
    operation_id = "stopConversation",
    tag = "conversations",
    summary = "Stop a conversation",
    params(("conversation_id" = Uuid, Path), crate::wire::IdempotencyKeyHeader),
    responses((status = 204, description = "No content"))
)]
pub(crate) async fn stop_conversation(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(conversation_id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    caller.require_resource(
        Action::ConversationUse,
        ResourceKind::Conversation,
        conversation_id,
    )?;
    let owner = caller.owner()?;
    let id = ConversationId(conversation_id);
    let key = crate::idempotency::key(&headers)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let fingerprint = crate::idempotency::fingerprint_path(
        &format!("/v1/conversations/{conversation_id}/stop"),
        b"",
    );
    crate::idempotency::precheck(
        &state.store,
        owner,
        "conversations.stop",
        key.as_deref(),
        &fingerprint,
    )
    .await?;
    let conversation = state
        .store
        .get_conversation(owner, id)
        .await?
        .ok_or_else(|| ApiError::NotFound("conversation not found".into()))?;
    let Some(key) = key else {
        state.store.stop_conversation(owner, id).await?;
        crate::recording_credentials::close_resource(
            ResourceKind::Conversation,
            conversation_id,
            crate::recording_credentials::CloseReason::SessionClosed,
        );
        crate::recording_credentials::close_session(
            conversation.session_id,
            crate::recording_credentials::CloseReason::SessionClosed,
        );
        return Ok(StatusCode::NO_CONTENT.into_response());
    };
    let result = state
        .store
        .idempotent(owner, "conversations.stop", &key, &fingerprint, |tx| {
            Box::pin(async move {
                if sap_store::stop_conversation_tx(tx, owner, id)
                    .await?
                    .is_none()
                {
                    return Err(sap_store::StoreError::NotFound(
                        "conversation not found".into(),
                    ));
                }
                Ok((StatusCode::NO_CONTENT.as_u16(), Vec::new()))
            })
        })
        .await?;
    if !result.replayed {
        let _ = state
            .store
            .release_session_quota(conversation.session_id.0)
            .await;
    }
    crate::recording_credentials::close_resource(
        ResourceKind::Conversation,
        conversation_id,
        crate::recording_credentials::CloseReason::SessionClosed,
    );
    crate::recording_credentials::close_session(
        conversation.session_id,
        crate::recording_credentials::CloseReason::SessionClosed,
    );
    let mut response = Response::new(Body::from(result.body));
    *response.status_mut() = StatusCode::from_u16(result.status)
        .map_err(|error| ApiError::Internal(error.to_string()))?;
    Ok(response)
}

struct ClaimRenewal(Option<tokio::task::JoinHandle<()>>);

impl ClaimRenewal {
    fn spawn(
        store: sap_store::Store,
        owner: ResourceOwner,
        operation: &'static str,
        key: String,
        claim_token: Uuid,
        interval: Duration,
    ) -> Self {
        let handle = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                match store
                    .renew_idempotent_claim(owner, operation, &key, claim_token)
                    .await
                {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(error) => {
                        tracing::warn!(%error, "failed to renew turn idempotency claim");
                        break;
                    }
                }
            }
        });
        Self(Some(handle))
    }
}

impl Drop for ClaimRenewal {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateTurn {
    #[schema(min_length = 1, pattern = "\\S")]
    text: String,
}

#[utoipa::path(
    post,
    path = "/v1/conversations/{conversation_id}/turns",
    operation_id = "createTurn",
    tag = "conversations",
    summary = "Create a conversation turn",
    params(("conversation_id" = Uuid, Path), crate::wire::IdempotencyKeyHeader),
    request_body = CreateTurn,
    responses((status = 200, description = "Successful response", body = crate::wire::CreatedTurn))
)]
pub(crate) async fn create_turn(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(conversation_id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    caller.require_resource(
        Action::ConversationUse,
        ResourceKind::Conversation,
        conversation_id,
    )?;
    let owner = caller.owner()?;
    let key = crate::idempotency::key(&headers)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let fingerprint = crate::idempotency::fingerprint_path(&conversation_id.to_string(), &body);
    crate::idempotency::precheck(
        &state.store,
        owner,
        "conversation_turns.create",
        key.as_deref(),
        &fingerprint,
    )
    .await?;
    let request: CreateTurn = crate::idempotency::parse_json(&headers, &body)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    if request.text.trim().is_empty() {
        return Err(ApiError::BadRequest("text must not be empty".into()));
    }
    let conversation = state
        .store
        .get_conversation(owner, ConversationId(conversation_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("conversation not found".into()))?;
    let user_ref = caller.user_ref().map(str::to_owned);
    let Some(key) = key else {
        if conversation.state != sap_domain::ConversationState::Active {
            return Err(ApiError::BadRequest("conversation is stopped".into()));
        }
        let agent = state
            .agent
            .as_ref()
            .ok_or_else(|| ApiError::Unavailable("LLM is not configured".into()))?;
        let llm_reservation =
            crate::quotas::reserve_llm_tokens(&state, owner, user_ref.as_deref(), &request.text)
                .await?;
        let attribution = sap_telemetry::MeasurementAttribution {
            tenant_id: Some(owner.tenant_id.0),
            app_id: Some(owner.app_id.0),
            user_ref: user_ref.clone(),
            conversation_id: Some(conversation.id.0),
            session_id: Some(conversation.session_id.0),
            machine: Some(sap_telemetry::machine_id()),
            key_prefix: Some(format!("chat:{}", conversation.id.0)),
            stage: Some("chat".into()),
            ..sap_telemetry::MeasurementAttribution::default()
        };
        let reply =
            sap_telemetry::with_measurement_attribution(attribution, agent.answer(&request.text))
                .await
                .map_err(ApiError::Upstream)?;
        record_llm_network(
            &state,
            owner,
            user_ref.as_deref(),
            agent,
            conversation.id.0,
            request.text.len() as u64,
            reply.len() as u64,
            Uuid::now_v7().to_string(),
        )
        .await;
        let tokens = crate::quotas::estimate_llm_tokens(&request.text, &reply);
        llm_reservation.settle(tokens).await?;
        let usage = sap_store::NewUsageRecord::new(
            owner,
            "chat",
            sap_domain::usage_dimensions::TOKENS,
            tokens as f64,
            sap_domain::UsageQuality::Estimated,
        )
        .user_ref(user_ref.as_deref())
        .conversation(conversation.id.0)
        .model(Some(agent.model().to_owned()), None);
        let turn_id = state
            .store
            .add_turn_with_usage(owner, conversation.id, &request.text, &reply, Some(usage))
            .await?;
        return Ok(Json(json!({
            "turn_id": turn_id,
            "reply": reply,
            "audio_url": format!("/v1/conversations/{conversation_id}/turns/{turn_id}/audio"),
        }))
        .into_response());
    };

    const OPERATION: &str = "conversation_turns.create";
    let claim_token = Uuid::new_v4();
    loop {
        match state
            .store
            .claim_idempotent(owner, OPERATION, &key, &fingerprint, claim_token)
            .await?
        {
            sap_store::IdempotentClaim::Replay(result) => {
                return crate::idempotency::json_response(result.status, result.body);
            }
            sap_store::IdempotentClaim::Pending => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            sap_store::IdempotentClaim::Claimed => {
                let current = match state.store.get_conversation(owner, conversation.id).await {
                    Ok(Some(conversation)) => conversation,
                    Ok(None) => {
                        let _ = state
                            .store
                            .release_idempotent_claim(owner, OPERATION, &key, claim_token)
                            .await;
                        return Err(ApiError::NotFound("conversation not found".into()));
                    }
                    Err(error) => {
                        let _ = state
                            .store
                            .release_idempotent_claim(owner, OPERATION, &key, claim_token)
                            .await;
                        return Err(ApiError::from(error));
                    }
                };
                if current.state != sap_domain::ConversationState::Active {
                    let _ = state
                        .store
                        .release_idempotent_claim(owner, OPERATION, &key, claim_token)
                        .await;
                    return Err(ApiError::BadRequest("conversation is stopped".into()));
                }
                let Some(agent) = state.agent.as_ref() else {
                    let _ = state
                        .store
                        .release_idempotent_claim(owner, OPERATION, &key, claim_token)
                        .await;
                    return Err(ApiError::Unavailable("LLM is not configured".into()));
                };
                let llm_reservation = match crate::quotas::reserve_llm_tokens(
                    &state,
                    owner,
                    user_ref.as_deref(),
                    &request.text,
                )
                .await
                {
                    Ok(reservation) => reservation,
                    Err(error) => {
                        let _ = state
                            .store
                            .release_idempotent_claim(owner, OPERATION, &key, claim_token)
                            .await;
                        return Err(error);
                    }
                };
                let renewal = ClaimRenewal::spawn(
                    state.store.clone(),
                    owner,
                    OPERATION,
                    key.clone(),
                    claim_token,
                    Duration::from_secs(60),
                );
                let attribution = sap_telemetry::MeasurementAttribution {
                    tenant_id: Some(owner.tenant_id.0),
                    app_id: Some(owner.app_id.0),
                    user_ref: user_ref.clone(),
                    conversation_id: Some(conversation.id.0),
                    session_id: Some(conversation.session_id.0),
                    machine: Some(sap_telemetry::machine_id()),
                    key_prefix: Some(format!("chat:{}:{}", conversation.id.0, key)),
                    stage: Some("chat".into()),
                    ..sap_telemetry::MeasurementAttribution::default()
                };
                let answer = sap_telemetry::with_measurement_attribution(
                    attribution,
                    agent.answer(&request.text),
                )
                .await;
                drop(renewal);
                let reply = match answer {
                    Ok(reply) => reply,
                    Err(error) => {
                        let _ = state
                            .store
                            .release_idempotent_claim(owner, OPERATION, &key, claim_token)
                            .await;
                        return Err(ApiError::Upstream(error));
                    }
                };
                record_llm_network(
                    &state,
                    owner,
                    user_ref.as_deref(),
                    agent,
                    conversation.id.0,
                    request.text.len() as u64,
                    reply.len() as u64,
                    format!("{}:{}", key, claim_token),
                )
                .await;
                let tokens = crate::quotas::estimate_llm_tokens(&request.text, &reply);
                if let Err(error) = llm_reservation.settle(tokens).await {
                    let _ = state
                        .store
                        .release_idempotent_claim(owner, OPERATION, &key, claim_token)
                        .await;
                    return Err(error);
                }
                let model = agent.model().to_owned();
                let result = state
                    .store
                    .complete_idempotent(owner, OPERATION, &key, claim_token, |tx| {
                        let text = request.text.clone();
                        let reply = reply.clone();
                        let user_ref = user_ref.clone();
                        let model = model.clone();
                        Box::pin(async move {
                            let usage = sap_store::NewUsageRecord::new(
                                owner,
                                "chat",
                                sap_domain::usage_dimensions::TOKENS,
                                tokens as f64,
                                sap_domain::UsageQuality::Estimated,
                            )
                            .user_ref(user_ref.as_deref())
                            .conversation(conversation.id.0)
                            .model(Some(model), None);
                            let turn_id = sap_store::add_turn_with_usage_tx(
                                tx,
                                owner,
                                conversation.id,
                                &text,
                                &reply,
                                Some(usage),
                            )
                            .await?;
                            let body = serde_json::to_vec(&json!({
                                "turn_id": turn_id,
                                "reply": reply,
                                "audio_url": format!(
                                    "/v1/conversations/{conversation_id}/turns/{turn_id}/audio"
                                ),
                            }))
                            .map_err(|error| {
                                sap_store::StoreError::InvalidData(error.to_string())
                            })?;
                            Ok((StatusCode::OK.as_u16(), body))
                        })
                    })
                    .await;
                match result {
                    Ok(result) => {
                        return crate::idempotency::json_response(result.status, result.body);
                    }
                    Err(error) => {
                        let _ = state
                            .store
                            .release_idempotent_claim(owner, OPERATION, &key, claim_token)
                            .await;
                        return Err(ApiError::from(error));
                    }
                }
            }
        }
    }
}

#[utoipa::path(
    post,
    path = "/v1/conversations/{conversation_id}/turns/{turn_id}/audio",
    operation_id = "uploadTurnAudio",
    tag = "conversations",
    summary = "Synthesize spoken audio for a turn",
    params(("conversation_id" = Uuid, Path), ("turn_id" = Uuid, Path)),
    responses((status = 202, description = "Successful response", body = inline(crate::wire::BinaryBody), content_type = "audio/wav"))
)]
pub(crate) async fn turn_audio(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path((conversation_id, turn_id)): Path<(Uuid, Uuid)>,
) -> Result<axum::response::Response, ApiError> {
    caller.require_resource(Action::TtsUse, ResourceKind::Conversation, conversation_id)?;
    let owner = caller.owner()?;
    let conversation = state
        .store
        .get_conversation(owner, ConversationId(conversation_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("conversation not found".into()))?;
    let turn = state
        .store
        .get_turn(owner, conversation.id, TurnId(turn_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("turn not found".into()))?;
    let tts = state
        .tts
        .as_ref()
        .ok_or_else(|| ApiError::Unavailable("TTS is not configured".into()))?;
    let voice = conversation.config.get("voice").and_then(Value::as_str);
    let language = conversation.config.get("language").and_then(Value::as_str);
    let user_ref = caller.user_ref().map(str::to_owned);
    let characters = turn.assistant_text.chars().count();
    let expected_cost = crate::spend::expected_tts_cost(&state, owner.tenant_id, characters).await;
    let reservation = crate::quotas::Reservation::create_with_cost(
        &state,
        owner,
        user_ref.as_deref(),
        "tts_characters_month",
        i64::try_from(characters).unwrap_or(i64::MAX),
        300,
        expected_cost,
    )
    .await?;
    let result = tts
        .start_for_user(
            &state.store,
            owner,
            user_ref.as_deref(),
            &turn.assistant_text,
            language,
            voice,
        )
        .await
        .map_err(|error| match error {
            TtsError::BadRequest(message) | TtsError::Unavailable(message) => {
                ApiError::BadRequest(message)
            }
            TtsError::Store(error) => ApiError::from(error),
        })?;
    state
        .store
        .append_usage_record(
            &sap_store::NewUsageRecord::new(
                owner,
                "synthesize",
                sap_domain::usage_dimensions::CHARACTERS,
                characters as f64,
                sap_domain::UsageQuality::Measured,
            )
            .key(format!("tts:{}:characters", result.request_id))
            .user_ref(user_ref.as_deref())
            .conversation(conversation_id)
            .session(conversation.session_id.0)
            .resource("speech_request", result.request_id),
        )
        .await?;
    reservation.commit().await?;
    Ok(crate::tts::tts_response(result))
}

#[utoipa::path(
    get,
    path = "/v1/conversations/{conversation_id}/stream",
    operation_id = "attachConversationStream",
    tag = "conversations",
    summary = "Attach the conversation WebSocket",
    params(("conversation_id" = Uuid, Path)),
    responses((status = 101, description = "WebSocket upgrade")),
    extensions(("x-websocket" = json!(true)))
)]
pub(crate) async fn attach_stream(
    State(state): State<AppState>,
    caller: Option<AuthCaller>,
    Path(conversation_id): Path<Uuid>,
    headers: axum::http::HeaderMap,
    source: Option<Extension<crate::api::ClientSource>>,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    if crate::recording_credentials::headers_leak_credentials(&headers) {
        return Err(ApiError::Unauthorized);
    }
    let caller = match caller {
        Some(AuthCaller(caller)) => caller,
        None => {
            let source = source
                .map(|Extension(crate::api::ClientSource(value))| value)
                .unwrap_or_else(|| "unknown".into());
            crate::recording_credentials::check_ws_handshake(&state, &source).await?;
            let pending = crate::recording_credentials::enter_pending(&source)?;
            let origin = headers
                .get(axum::http::header::ORIGIN)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let source_key = format!("source:{source}");
            return Ok(upgrade
                .on_upgrade(move |mut socket| async move {
                    let authenticated = crate::recording_credentials::authenticate_socket(
                        &state,
                        &mut socket,
                        ResourceKind::Conversation,
                        conversation_id,
                        "stream",
                        origin.as_deref(),
                        &source_key,
                    )
                    .await;
                    let (caller, credential, _) = match authenticated {
                        Ok(value) => value,
                        Err(()) => return,
                    };
                    drop(pending);
                    let _ = serve_pending_conversation(
                        socket,
                        state,
                        caller,
                        credential,
                        conversation_id,
                    )
                    .await;
                })
                .into_response());
        }
    };
    caller.require_resource(
        Action::ConversationUse,
        ResourceKind::Conversation,
        conversation_id,
    )?;
    let owner = caller.owner()?;
    let conversation = state
        .store
        .get_conversation(owner, ConversationId(conversation_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("conversation not found".into()))?;
    let session = state
        .store
        .get_session(owner, conversation.session_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("session not found".into()))?;
    let forward_owner = crate::session::cluster_session_owner(&state, session.id).await?;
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
        crate::compliance::validate_backends(&state, caller.tenant_id, &requirements).await?;
    }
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
    let ws_guard = sap_telemetry::GaugeGuard::increment(
        sap_telemetry::global(),
        sap_telemetry::spec::SAP_API_WEBSOCKETS_OPEN,
        &[("sap.websocket.operation", "conversation")],
    );
    let connection_guard = crate::recording_credentials::register_connection(
        owner,
        Some(caller.principal_id),
        ResourceKind::Conversation,
        conversation_id,
        Some(conversation.session_id.0),
    );
    if let Some(owner_node) = forward_owner {
        let connection = crate::forward::open_forward_stream(
            &state,
            &owner_node,
            crate::forward::ForwardStreamOptions {
                kind: sap_cluster::ForwardKind::ConversationStream,
                owner,
                resource_id: conversation_id,
                after: 0,
                expires_at,
                user_ref,
            },
        )
        .await?;
        return Ok(upgrade
            .on_upgrade(move |socket| async move {
                let _guard = ws_guard;
                let _reservation = reservation;
                let _connection = connection_guard;
                crate::forward::bridge_websocket(socket, connection).await;
            })
            .into_response());
    }
    Ok(upgrade
        .on_upgrade(move |socket| async move {
            let _guard = ws_guard;
            let _reservation = reservation;
            let mut guarded = crate::recording_credentials::GuardedSocket::new(
                socket,
                connection_guard,
                state.store.clone(),
                None,
            );
            handle_conversation_socket(
                &mut guarded,
                state,
                owner,
                conversation,
                expires_at,
                user_ref,
            )
            .await;
        })
        .into_response())
}

async fn serve_pending_conversation(
    mut socket: WebSocket,
    state: AppState,
    caller: Caller,
    credential: crate::recording_credentials::SocketCredential,
    conversation_id: Uuid,
) -> Result<(), ApiError> {
    let result = async {
        caller.require_resource(
            Action::ConversationUse,
            ResourceKind::Conversation,
            conversation_id,
        )?;
        let owner = caller.owner()?;
        let conversation = state
            .store
            .get_conversation(owner, ConversationId(conversation_id))
            .await?
            .ok_or_else(|| ApiError::NotFound("conversation not found".into()))?;
        if let crate::recording_credentials::SocketCredential::Reconnect { session_id } =
            &credential
            && *session_id != conversation.session_id
        {
            return Err(ApiError::Unauthorized);
        }
        let session = state
            .store
            .get_session(owner, conversation.session_id)
            .await?
            .ok_or_else(|| ApiError::NotFound("session not found".into()))?;
        crate::recording_credentials::check_authenticated_handshake(&state, &caller).await?;
        let forward_owner = crate::session::cluster_session_owner(&state, session.id).await?;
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
            crate::compliance::validate_backends(&state, caller.tenant_id, &requirements).await?;
        }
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
        let ws_guard = sap_telemetry::GaugeGuard::increment(
            sap_telemetry::global(),
            sap_telemetry::spec::SAP_API_WEBSOCKETS_OPEN,
            &[("sap.websocket.operation", "conversation")],
        );
        let (token, token_hash) = crate::recording_credentials::issue_reconnect(
            &state,
            &caller,
            ResourceKind::Conversation,
            conversation_id,
            conversation.session_id,
            "stream",
        )
        .await?;
        Ok::<_, ApiError>((
            owner,
            conversation,
            forward_owner,
            expires_at,
            user_ref,
            reservation,
            ws_guard,
            token,
            token_hash,
        ))
    }
    .await;
    let (
        owner,
        conversation,
        forward_owner,
        expires_at,
        user_ref,
        reservation,
        ws_guard,
        token,
        token_hash,
    ) = match result {
        Ok(value) => value,
        Err(error) => {
            crate::recording_credentials::send_api_error_close(&mut socket, &error).await;
            return Err(error);
        }
    };
    let connection_guard = crate::recording_credentials::register_connection(
        owner,
        Some(caller.principal_id),
        ResourceKind::Conversation,
        conversation_id,
        Some(conversation.session_id.0),
    );
    crate::recording_stream::send_authenticated(
        &mut socket,
        &token,
        "stream",
        ResourceKind::Conversation,
        conversation_id,
        conversation.session_id,
        json!({}),
    )
    .await;
    let _guard = ws_guard;
    let _reservation = reservation;
    if let Some(owner_node) = forward_owner {
        let connection = crate::forward::open_forward_stream(
            &state,
            &owner_node,
            crate::forward::ForwardStreamOptions {
                kind: sap_cluster::ForwardKind::ConversationStream,
                owner,
                resource_id: conversation_id,
                after: 0,
                expires_at,
                user_ref,
            },
        )
        .await?;
        let _connection = connection_guard;
        crate::forward::bridge_websocket(socket, connection).await;
        return Ok(());
    }
    let mut guarded = crate::recording_credentials::GuardedSocket::new(
        socket,
        connection_guard,
        state.store.clone(),
        Some(token_hash),
    );
    handle_conversation_socket(
        &mut guarded,
        state,
        owner,
        conversation,
        expires_at,
        user_ref,
    )
    .await;
    Ok(())
}

pub(crate) async fn handle_conversation_socket<S: crate::forward::LiveSocket>(
    socket: &mut S,
    state: AppState,
    owner: ResourceOwner,
    conversation: sap_store::ConversationRecord,
    expires_at: Option<tokio::time::Instant>,
    user_ref: Option<String>,
) {
    let Ok(Some(session)) = state
        .store
        .get_session(owner, conversation.session_id)
        .await
    else {
        return;
    };
    let mut metered = crate::metering::MeteredSocket::new(
        socket,
        state.store.clone(),
        owner,
        user_ref.clone(),
        Some(conversation.session_id.0),
        None,
        state.audio_stores.classifier().client_class,
    );
    let socket = &mut metered;
    let wake_phrases: Vec<String> = conversation
        .config
        .get("wake_phrases")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .filter(|value| !value.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let wake_tolerance = conversation
        .config
        .get("wake_phrase_tolerance")
        .and_then(Value::as_f64)
        .unwrap_or(0.3);
    let wake_matcher = crate::wake::WakeMatcher::new(&wake_phrases, wake_tolerance);
    let wake_backend = conversation
        .config
        .get("wake_backend")
        .and_then(Value::as_str)
        .unwrap_or("text");
    let mut acoustic_wake: Option<Box<dyn sap_wake::AcousticWakeSession>> =
        if wake_backend == "acoustic" && !wake_phrases.is_empty() {
            state
                .acoustic_wake
                .as_ref()
                .and_then(|backend| backend.start(&wake_phrases).ok())
        } else {
            None
        };
    let silence_ms = conversation
        .config
        .get("end_of_thought_silence_ms")
        .and_then(Value::as_u64)
        .unwrap_or(1000);
    let mut active = wake_matcher.is_empty();
    let mut live = match crate::session::LiveSession::new(&state, owner, session.clone()).await {
        Ok(live) => Some(live),
        Err(error) => {
            let _ = crate::session::send(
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
    };
    let mut last_audio = Instant::now();
    let mut last_transcript = None;
    let mut last_transcript_change = Instant::now();
    let mut last_transcript_text = String::new();
    let mut last_live: HashMap<(u16, u16), Instant> = HashMap::new();
    let mut pending: Option<Message> = None;
    let mut last_tenant_check = Instant::now();

    loop {
        if last_tenant_check.elapsed() >= Duration::from_millis(300) {
            last_tenant_check = Instant::now();
            if matches!(
                state.store.tenant_is_active(owner.tenant_id).await,
                Ok(false)
            ) {
                crate::session::close_for_inactive_tenant(socket).await;
                break;
            }
            if let Ok(Some(reset_at)) = state.store.spend_limit_reached(owner.tenant_id).await {
                let _ = state.store.close_session(owner, session.id).await;
                crate::session::warn_spend_limit_and_close(socket, &reset_at).await;
                break;
            }
            if let Some(user_ref) = user_ref.as_deref()
                && matches!(
                    state.store.user_deletion_pending(owner, user_ref).await,
                    Ok(true)
                )
            {
                crate::session::close_for_inactive_tenant(socket).await;
                break;
            }
        }
        if state.shutdown.is_draining() {
            crate::session::send_reconnect(socket).await;
            break;
        }
        if expires_at.is_some_and(|deadline| tokio::time::Instant::now() >= deadline) {
            let _ = crate::session::send(
                socket,
                json!({"type": "error", "code": "credential_expired", "fatal": true}),
            )
            .await;
            break;
        }
        let message = if let Some(message) = pending.take() {
            Some(message)
        } else {
            match tokio::time::timeout(Duration::from_millis(100), socket.recv()).await {
                Ok(Some(Ok(message))) => Some(message),
                Ok(Some(Err(_))) | Ok(None) => break,
                Err(_) => None,
            }
        };
        match message {
            Some(Message::Binary(bytes)) => {
                let chunk = match crate::upload::parse_chunk(&bytes) {
                    Ok(chunk) => chunk,
                    Err(error) => {
                        let _ = crate::session::send(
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
                match crate::upload::store_chunk_inner(
                    &state,
                    owner,
                    user_ref.as_deref(),
                    session.id,
                    &chunk,
                    false,
                )
                .await
                {
                    Ok(ack) => {
                        let _ = crate::session::send(socket, ack).await;
                    }
                    Err(error) => {
                        let _ = crate::session::send(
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
                }
                if let Some(live) = &mut live
                    && let Err(error) = live
                        .push_chunk(chunk.stream_id, chunk.channel_index, chunk.payload)
                        .await
                {
                    tracing::debug!(%error, "conversation live audio buffering deferred");
                }
                last_audio = Instant::now();
                let track_key = (chunk.stream_id, chunk.channel_index);
                let streaming = state
                    .live_transcriber
                    .as_ref()
                    .is_some_and(|transcriber| transcriber.supports_streaming());
                let due = streaming
                    || last_live
                        .get(&track_key)
                        .is_none_or(|instant| instant.elapsed() >= Duration::from_millis(500));
                let update = if due {
                    match &mut live {
                        Some(live) => match live
                            .publish_track(&state, chunk.stream_id, chunk.channel_index)
                            .await
                        {
                            Ok(update) => update,
                            Err(error) => {
                                tracing::debug!(%error, "conversation live transcription deferred");
                                None
                            }
                        },
                        None => None,
                    }
                } else {
                    None
                };
                if let Some(update) = update {
                    let stream_id = update.stream_id;
                    let channel_index = update.channel_index;
                    let transcript = update.transcript;
                    let new_pcm = update.new_pcm;
                    last_live.insert((stream_id, channel_index), Instant::now());
                    let text = transcript_text(&transcript);
                    let _ = crate::session::send(
                        socket,
                        json!({
                            "type": "transcript",
                            "stream_id": stream_id,
                            "channel_index": channel_index,
                            "transcript": transcript,
                        }),
                    )
                    .await;
                    let acoustic_match = acoustic_wake
                        .as_mut()
                        .and_then(|wake| wake.accept(&new_pcm).ok().flatten());
                    if !active
                        && let Some(matched) = acoustic_match
                            .or_else(|| wake_matcher.matches(&text).map(str::to_owned))
                    {
                        active = true;
                        let _ = crate::session::send(
                            socket,
                            json!({"type": "wake_detected", "matched_phrase": matched}),
                        )
                        .await;
                    }
                    if text != last_transcript_text {
                        last_transcript_text = text.clone();
                        last_transcript_change = Instant::now();
                    }
                    last_transcript = (!text.trim().is_empty()).then_some(text);
                }
            }
            Some(Message::Text(text)) => {
                if let Ok(control) = serde_json::from_str::<Control>(&text) {
                    match control {
                        Control::Stop => {
                            let _ = state.store.stop_conversation(owner, conversation.id).await;
                            let _ = crate::session::send(socket, json!({"type": "stopped"})).await;
                            break;
                        }
                    }
                }
            }
            Some(Message::Close(_)) => break,
            _ => {
                let stable = last_transcript_change.elapsed() >= Duration::from_millis(300);
                let complete = last_transcript.as_deref().is_some_and(text_looks_complete);
                let max_wait = last_audio.elapsed() >= Duration::from_millis(silence_ms);
                if active
                    && ((stable && complete) || max_wait)
                    && let Some(text) = last_transcript.take()
                {
                    pending = run_agent_turn(
                        socket,
                        &state,
                        owner,
                        &conversation,
                        &text,
                        user_ref.as_deref(),
                    )
                    .await;
                    last_audio = Instant::now();
                    last_transcript_change = Instant::now();
                    last_transcript_text.clear();
                }
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Control {
    Stop,
}

fn text_looks_complete(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed
        .chars()
        .last()
        .is_some_and(|c| matches!(c, '.' | '?' | '!' | '。' | '？' | '！'))
    {
        return true;
    }
    let lower = trimmed.to_lowercase();
    let words: Vec<&str> = lower.split_whitespace().collect();
    if words.len() < 2 {
        return false;
    }
    let last = words.last().copied().unwrap_or("");
    !matches!(
        last,
        "and"
            | "or"
            | "but"
            | "because"
            | "so"
            | "the"
            | "a"
            | "an"
            | "to"
            | "of"
            | "for"
            | "with"
            | "um"
            | "uh"
    )
}

fn transcript_text(transcript: &sap_domain::Transcript) -> String {
    transcript
        .utterances
        .iter()
        .map(|utterance| utterance.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

async fn run_agent_turn<S: crate::forward::LiveSocket>(
    socket: &mut S,
    state: &AppState,
    owner: ResourceOwner,
    conversation: &sap_store::ConversationRecord,
    text: &str,
    user_ref: Option<&str>,
) -> Option<Message> {
    let mut shutdown = state.shutdown.subscribe();
    let Some(agent) = &state.agent else {
        let _ = crate::session::send(
            socket,
            json!({"type": "error", "message": "LLM is not configured"}),
        )
        .await;
        return None;
    };
    let llm_reservation =
        match crate::quotas::reserve_llm_tokens(state, owner, user_ref, text).await {
            Ok(reservation) => reservation,
            Err(error) => {
                let _ = crate::session::send(
                    socket,
                    json!({"type": "error", "message": error.to_string()}),
                )
                .await;
                return None;
            }
        };
    let stream_key = format!("{}:{}", conversation.id.0, Uuid::now_v7());
    record_llm_outbound(
        state,
        owner,
        user_ref,
        agent,
        conversation.id.0,
        text.len() as u64,
        &stream_key,
    )
    .await;
    let attribution = sap_telemetry::MeasurementAttribution {
        tenant_id: Some(owner.tenant_id.0),
        app_id: Some(owner.app_id.0),
        user_ref: user_ref.map(str::to_owned),
        conversation_id: Some(conversation.id.0),
        session_id: Some(conversation.session_id.0),
        machine: Some(sap_telemetry::machine_id()),
        key_prefix: Some(format!("chat:{}", conversation.id.0)),
        stage: Some("chat".into()),
        ..sap_telemetry::MeasurementAttribution::default()
    };
    let mut token_rx =
        match sap_telemetry::with_measurement_attribution(attribution, agent.stream_answer(text))
            .await
        {
            Ok(receiver) => receiver,
            Err(error) => {
                let _ =
                    crate::session::send(socket, json!({"type": "error", "message": error})).await;
                return None;
            }
        };
    let (sentence_tx, mut sentence_rx) = mpsc::unbounded_channel::<Result<String, String>>();
    let inbound_store = state.store.clone();
    let inbound_owner = owner;
    let inbound_user_ref = user_ref.map(str::to_owned);
    let inbound_key = stream_key.clone();
    let inbound_conversation = conversation.id.0;
    tokio::spawn(async move {
        let mut accumulator = SentenceAccumulator::default();
        let mut total_bytes = 0_u64;
        while let Some(token) = token_rx.recv().await {
            match token {
                Ok(delta) => {
                    total_bytes = total_bytes.saturating_add(delta.len() as u64);
                    for sentence in accumulator.push(&delta) {
                        if sentence_tx.send(Ok(sentence)).is_err() {
                            return;
                        }
                    }
                }
                Err(error) => {
                    let _ = sentence_tx.send(Err(error));
                    return;
                }
            }
        }
        if let Some(sentence) = accumulator.finish() {
            let _ = sentence_tx.send(Ok(sentence));
        }
        crate::metering::record_network_quality(
            &inbound_store,
            inbound_owner,
            "model_call",
            sap_domain::NetworkDirection::In,
            sap_domain::NetworkClass::Internet,
            total_bytes,
            None,
            inbound_user_ref.as_deref(),
            None,
            None,
            None,
            Some(inbound_conversation),
            None,
            format!("network:model_call:chat:{inbound_key}:in"),
            sap_domain::UsageQuality::Estimated,
        )
        .await;
    });
    let language = conversation.config.get("language").and_then(Value::as_str);
    let voice = conversation.config.get("voice").and_then(Value::as_str);
    let mut sentences = Vec::new();
    loop {
        let sentence = tokio::select! {
            biased;
            () = crate::shutdown::wait_for_drain(&mut shutdown) => {
                return Some(Message::Close(None));
            }
            sentence = sentence_rx.recv() => match sentence {
                Some(Ok(sentence)) => sentence,
                Some(Err(error)) => {
                    let _ = crate::session::send(socket, json!({"type": "error", "message": error})).await;
                    return None;
                }
                None => break,
            },
            message = socket.recv() => match message {
                Some(Ok(Message::Binary(bytes))) => {
                    let _ = crate::session::send(socket, json!({"type": "barge_in"})).await;
                    return Some(Message::Binary(bytes));
                }
                Some(Ok(Message::Close(frame))) => return Some(Message::Close(frame)),
                Some(Err(_)) | None => return Some(Message::Close(None)),
                _ => continue,
            }
        };
        sentences.push(sentence.clone());
        let _ = crate::session::send(socket, json!({"type": "assistant_delta", "text": sentence}))
            .await;
        let Some(tts) = &state.tts else {
            continue;
        };
        let tts_reservation = match crate::quotas::Reservation::create(
            state,
            owner,
            user_ref,
            "tts_characters_month",
            i64::try_from(sentence.chars().count()).unwrap_or(i64::MAX),
            300,
        )
        .await
        {
            Ok(reservation) => reservation,
            Err(error) => {
                let _ = crate::session::send(
                    socket,
                    json!({"type": "error", "message": error.to_string()}),
                )
                .await;
                continue;
            }
        };
        let Ok(mut audio) = tts
            .start_for_user(&state.store, owner, user_ref, &sentence, language, voice)
            .await
        else {
            continue;
        };
        let _ = state
            .store
            .append_usage_record(
                &sap_store::NewUsageRecord::new(
                    owner,
                    "synthesize",
                    sap_domain::usage_dimensions::CHARACTERS,
                    sentence.chars().count() as f64,
                    sap_domain::UsageQuality::Measured,
                )
                .key(format!("tts:{}:characters", audio.request_id))
                .user_ref(user_ref)
                .conversation(conversation.id.0)
                .session(conversation.session_id.0)
                .resource("speech_request", audio.request_id),
            )
            .await;
        if let Err(error) = tts_reservation.commit().await {
            let _ = crate::session::send(
                socket,
                json!({"type": "error", "message": error.to_string()}),
            )
            .await;
        }
        let _ = crate::session::send(
            socket,
            json!({"type": "tts_start", "request_id": audio.request_id}),
        )
        .await;
        loop {
            tokio::select! {
                biased;
                () = crate::shutdown::wait_for_drain(&mut shutdown) => {
                    return Some(Message::Close(None));
                }
                chunk = audio.stream.next() => match chunk {
                    Some(Ok(bytes)) => {
                        if socket.send(Message::Binary(bytes)).await.is_err() {
                            return Some(Message::Close(None));
                        }
                    }
                    Some(Err(_)) | None => break,
                },
                message = socket.recv() => match message {
                    Some(Ok(Message::Binary(bytes))) => {
                        let _ = state.store.cancel_tts_request(owner, audio.request_id).await;
                        let _ = crate::session::send(socket, json!({"type": "barge_in"})).await;
                        return Some(Message::Binary(bytes));
                    }
                    Some(Ok(Message::Close(frame))) => return Some(Message::Close(frame)),
                    Some(Err(_)) | None => return Some(Message::Close(None)),
                    _ => {}
                }
            }
        }
    }
    let reply = sentences.join(" ");
    let tokens = crate::quotas::estimate_llm_tokens(text, &reply);
    if let Err(error) = llm_reservation.settle(tokens).await {
        let _ = crate::session::send(
            socket,
            json!({"type": "error", "message": error.to_string()}),
        )
        .await;
        return None;
    }
    let usage = sap_store::NewUsageRecord::new(
        owner,
        "chat",
        sap_domain::usage_dimensions::TOKENS,
        tokens as f64,
        sap_domain::UsageQuality::Estimated,
    )
    .user_ref(user_ref)
    .conversation(conversation.id.0)
    .model(Some(agent.model().to_owned()), None);
    if let Err(error) = state
        .store
        .add_turn_with_usage(owner, conversation.id, text, &reply, Some(usage))
        .await
    {
        let _ = crate::session::send(
            socket,
            json!({"type": "error", "message": error.to_string()}),
        )
        .await;
        return None;
    }
    let _ = crate::session::send(socket, json!({"type": "assistant_text", "text": reply})).await;
    let _ = crate::session::send(socket, json!({"type": "tts_end"})).await;
    None
}

async fn record_llm_outbound(
    state: &AppState,
    owner: ResourceOwner,
    user_ref: Option<&str>,
    agent: &AgentService,
    conversation_id: Uuid,
    request_bytes: u64,
    key: &str,
) {
    let class = state.audio_stores.classifier().classify_url(agent.url());
    crate::metering::record_network_quality(
        &state.store,
        owner,
        "model_call",
        sap_domain::NetworkDirection::Out,
        class,
        request_bytes.saturating_add(256),
        Some(agent.url()),
        user_ref,
        None,
        None,
        None,
        Some(conversation_id),
        None,
        format!("network:model_call:chat:{key}:out"),
        sap_domain::UsageQuality::Estimated,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn record_llm_network(
    state: &AppState,
    owner: ResourceOwner,
    user_ref: Option<&str>,
    agent: &AgentService,
    conversation_id: Uuid,
    request_bytes: u64,
    response_bytes: u64,
    key: String,
) {
    record_llm_outbound(
        state,
        owner,
        user_ref,
        agent,
        conversation_id,
        request_bytes,
        &key,
    )
    .await;
    let class = state.audio_stores.classifier().classify_url(agent.url());
    crate::metering::record_network_quality(
        &state.store,
        owner,
        "model_call",
        sap_domain::NetworkDirection::In,
        class,
        response_bytes,
        Some(agent.url()),
        user_ref,
        None,
        None,
        None,
        Some(conversation_id),
        None,
        format!("network:model_call:chat:{key}:in"),
        sap_domain::UsageQuality::Estimated,
    )
    .await;
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use sap_domain::{AppId, ResourceOwner, TenantId};
    use sap_store::Store;

    use super::ClaimRenewal;

    #[tokio::test]
    async fn dropping_renewal_guard_stops_renewing_and_lets_claim_expire() {
        let url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
        let store = Store::connect(&url).await.unwrap();
        let mut lock = store.pool().acquire().await.unwrap();
        sqlx::query("SELECT pg_advisory_lock(424247)")
            .execute(&mut *lock)
            .await
            .unwrap();
        let suffix = uuid::Uuid::new_v4().simple().to_string();
        let tenant = TenantId::new();
        store
            .create_tenant(tenant, &format!("renew-tenant-{suffix}"))
            .await
            .unwrap();
        let app = AppId::new();
        store
            .create_app(app, tenant, &format!("renew-app-{suffix}"))
            .await
            .unwrap();
        let owner = ResourceOwner {
            tenant_id: tenant,
            app_id: app,
        };
        let token = uuid::Uuid::new_v4();
        assert_eq!(
            store
                .claim_idempotent(owner, "renew.test", "key", b"body", token)
                .await
                .unwrap(),
            sap_store::IdempotentClaim::Claimed
        );
        let initial: f64 = sqlx::query_scalar(
            "SELECT extract(epoch FROM claim_expires_at)::float8 FROM idempotency_records \
             WHERE tenant_id = $1 AND app_id = $2 AND operation = 'renew.test' AND key = 'key'",
        )
        .bind(tenant.0)
        .bind(app.0)
        .fetch_one(store.pool())
        .await
        .unwrap();

        let renewal_store = store.clone();
        let holder = tokio::spawn(async move {
            let _guard = ClaimRenewal::spawn(
                renewal_store,
                owner,
                "renew.test",
                "key".into(),
                token,
                Duration::from_millis(10),
            );
            std::future::pending::<()>().await;
        });
        let mut renewed = false;
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let current: f64 = sqlx::query_scalar(
                "SELECT extract(epoch FROM claim_expires_at)::float8 FROM idempotency_records \
                 WHERE tenant_id = $1 AND app_id = $2 AND operation = 'renew.test' AND key = 'key'",
            )
            .bind(tenant.0)
            .bind(app.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
            if current > initial {
                renewed = true;
                break;
            }
        }
        assert!(renewed, "renewal task should extend the claim");
        holder.abort();
        let _ = holder.await;

        let after_drop: f64 = sqlx::query_scalar(
            "SELECT extract(epoch FROM claim_expires_at)::float8 FROM idempotency_records \
             WHERE tenant_id = $1 AND app_id = $2 AND operation = 'renew.test' AND key = 'key'",
        )
        .bind(tenant.0)
        .bind(app.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
        let still: f64 = sqlx::query_scalar(
            "SELECT extract(epoch FROM claim_expires_at)::float8 FROM idempotency_records \
             WHERE tenant_id = $1 AND app_id = $2 AND operation = 'renew.test' AND key = 'key'",
        )
        .bind(tenant.0)
        .bind(app.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(after_drop, still, "dropping the handler must stop renewal");
        sqlx::query(
            "UPDATE idempotency_records SET claim_expires_at = now() - interval '1 second' \
             WHERE tenant_id = $1 AND app_id = $2 AND operation = 'renew.test' AND key = 'key'",
        )
        .bind(tenant.0)
        .bind(app.0)
        .execute(store.pool())
        .await
        .unwrap();
        assert_eq!(
            store
                .claim_idempotent(owner, "renew.test", "key", b"body", uuid::Uuid::new_v4())
                .await
                .unwrap(),
            sap_store::IdempotentClaim::Claimed
        );
    }
}
