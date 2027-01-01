use std::pin::Pin;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use sap_domain::{ResourceKind, ResourceOwner};
use sap_store::Store;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{Action, AuthCaller};
use crate::lid;

const PRIMARY_LANGUAGES: &[&str] = &["en", "zh", "ja", "ko", "de", "fr", "ru", "pt", "es", "it"];
const FALLBACK_LANGUAGES: &[&str] = &[
    "ar", "da", "de", "el", "en", "es", "fi", "fr", "he", "hi", "it", "ja", "ko", "ms", "nl", "no",
    "pl", "pt", "ru", "sv", "sw", "tr", "zh",
];

pub struct TtsService {
    client: reqwest::Client,
    primary_url: Option<String>,
    fallback_url: Option<String>,
    default_voice: String,
    internal_token: Option<String>,
    cancel_tx: broadcast::Sender<Uuid>,
}

pub struct TtsStream {
    pub request_id: Uuid,
    pub stream: Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>>,
}

#[derive(Debug, thiserror::Error)]
pub enum TtsError {
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Unavailable(String),
    #[error(transparent)]
    Store(#[from] sap_store::StoreError),
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct TtsRequest {
    #[schema(min_length = 1, max_length = 10000)]
    text: String,
    #[serde(default)]
    #[schema(nullable = false)]
    language: Option<String>,
    #[serde(default)]
    #[schema(nullable = false)]
    voice: Option<String>,
}

impl TtsService {
    pub fn new(
        primary_url: Option<String>,
        fallback_url: Option<String>,
        default_voice: String,
    ) -> Self {
        let (cancel_tx, _) = broadcast::channel(256);
        Self {
            client: reqwest::Client::new(),
            primary_url,
            fallback_url,
            default_voice,
            internal_token: None,
            cancel_tx,
        }
    }

    /// Sends a service bearer token to internal model services.
    pub fn with_internal_token(mut self, token: Option<String>) -> Self {
        self.internal_token = token;
        self
    }

    /// Returns the configured primary model endpoint, when present.
    #[must_use]
    pub fn primary_url(&self) -> Option<&str> {
        self.primary_url.as_deref()
    }

    /// Returns the configured fallback model endpoint, when present.
    #[must_use]
    pub fn fallback_url(&self) -> Option<&str> {
        self.fallback_url.as_deref()
    }

    /// Returns the sender fed by Postgres TTS cancellation notifications.
    pub fn cancel_sender(&self) -> broadcast::Sender<Uuid> {
        self.cancel_tx.clone()
    }

    fn tier_url(&self, language: &str) -> Option<&str> {
        let normalized = lid::normalize_language(language);
        let primary = normalized.split('-').next().unwrap_or("");
        if PRIMARY_LANGUAGES.contains(&primary)
            && let Some(url) = &self.primary_url
        {
            return Some(url);
        }
        if FALLBACK_LANGUAGES.contains(&primary) {
            return self.fallback_url.as_deref();
        }
        None
    }

    async fn open_upstream(
        &self,
        url: &str,
        text: &str,
        language: &str,
        voice: &str,
    ) -> Result<(reqwest::Response, sap_telemetry::model_call::ModelCall), String> {
        let call = sap_telemetry::model_call::ModelCall::start(
            "synthesize",
            crate::telemetry::model_name_from_url(url),
            url,
        );
        let mut request = call
            .attach(
                self.client
                    .post(format!("{}/v1/audio/speech", url.trim_end_matches('/'))),
            )
            .header("x-sap-usage-stream", "1");
        if let Some(token) = &self.internal_token {
            request = request.bearer_auth(token);
        }
        let response = request
            .json(&json!({
                "input": text,
                "language": language,
                "voice": voice,
                "response_format": "wav",
                "stream": true,
            }))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            let status = response.status();
            let usage = response
                .json::<serde_json::Value>()
                .await
                .ok()
                .and_then(|value| value.get("usage").cloned())
                .and_then(|value| serde_json::from_value(value).ok());
            call.fail_with_usage("http_status", usage);
            return Err(format!("upstream returned {status}"));
        }
        Ok((response, call))
    }

    /// Starts a cancellable streaming synthesis request.
    pub async fn start(
        &self,
        store: &Store,
        owner: ResourceOwner,
        text: &str,
        language: Option<&str>,
        voice: Option<&str>,
    ) -> Result<TtsStream, TtsError> {
        self.start_for_user(store, owner, None, text, language, voice)
            .await
    }

    /// Starts synthesis attributed to an app-local user reference.
    pub async fn start_for_user(
        &self,
        store: &Store,
        owner: ResourceOwner,
        user_ref: Option<&str>,
        text: &str,
        language: Option<&str>,
        voice: Option<&str>,
    ) -> Result<TtsStream, TtsError> {
        self.start_inner(
            store,
            owner,
            Uuid::now_v7(),
            true,
            user_ref,
            text,
            language,
            voice,
        )
        .await
    }

    /// Starts synthesis for a pre-created, grant-addressable TTS request.
    pub async fn start_existing(
        &self,
        store: &Store,
        owner: ResourceOwner,
        id: Uuid,
        text: &str,
        language: Option<&str>,
        voice: Option<&str>,
    ) -> Result<TtsStream, TtsError> {
        self.start_existing_for_user(store, owner, id, None, text, language, voice)
            .await
    }

    /// Starts synthesis for an existing request attributed to an app-local user reference.
    #[allow(clippy::too_many_arguments)]
    pub async fn start_existing_for_user(
        &self,
        store: &Store,
        owner: ResourceOwner,
        id: Uuid,
        user_ref: Option<&str>,
        text: &str,
        language: Option<&str>,
        voice: Option<&str>,
    ) -> Result<TtsStream, TtsError> {
        if let Some(user_ref) = user_ref {
            store.set_tts_request_user_ref(owner, id, user_ref).await?;
        }
        self.start_inner(store, owner, id, false, user_ref, text, language, voice)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn start_inner(
        &self,
        store: &Store,
        owner: ResourceOwner,
        id: Uuid,
        create_record: bool,
        user_ref: Option<&str>,
        text: &str,
        language: Option<&str>,
        voice: Option<&str>,
    ) -> Result<TtsStream, TtsError> {
        if text.trim().is_empty() {
            return Err(TtsError::BadRequest("text must not be empty".into()));
        }
        if text.chars().count() > 10_000 {
            return Err(TtsError::BadRequest("text exceeds 10000 characters".into()));
        }
        let language = lid::resolve_language(text, language)
            .ok_or_else(|| TtsError::BadRequest("could not determine language".into()))?;
        let url = self
            .tier_url(&language)
            .ok_or_else(|| TtsError::BadRequest(format!("language not supported: {language}")))?
            .to_owned();
        let voice = voice
            .map(str::to_owned)
            .unwrap_or_else(|| self.default_voice.clone());
        if create_record {
            store
                .create_tts_request_for_user(owner, id, user_ref)
                .await?;
        }
        let attribution = sap_telemetry::MeasurementAttribution {
            tenant_id: Some(owner.tenant_id.0),
            app_id: Some(owner.app_id.0),
            resource_kind: Some("speech_request".into()),
            resource_id: Some(id),
            machine: Some(sap_telemetry::machine_id()),
            key_prefix: Some(format!("tts:{id}")),
            stage: Some("synthesize".into()),
            ..sap_telemetry::MeasurementAttribution::default()
        };
        let (upstream, upstream_call) =
            match self.open_upstream(&url, text, &language, &voice).await {
                Ok(response) => response,
                Err(primary_error) => {
                    let fallback = self
                        .fallback_url
                        .as_deref()
                        .filter(|fallback| *fallback != url)
                        .ok_or_else(|| TtsError::BadRequest(primary_error.clone()))?;
                    self.open_upstream(fallback, text, &language, &voice)
                        .await
                        .map_err(TtsError::BadRequest)?
                }
            };
        let usage_stream = upstream
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains("ndjson"));
        let mut upstream_call = Some(upstream_call);
        let mut cancel_rx = self.cancel_tx.subscribe();
        let stream: Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>> = Box::pin(
            async_stream::try_stream! {
                use base64::Engine as _;
                let attribution = attribution.clone();
                let mut upstream = Box::pin(upstream.bytes_stream());
                let mut buffer = String::new();
                loop {
                    tokio::select! {
                        cancelled = cancel_rx.recv() => {
                            match cancelled {
                                Ok(cancelled_id) if cancelled_id == id => break,
                                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                                Err(broadcast::error::RecvError::Closed) => break,
                            }
                        }
                        chunk = upstream.next() => {
                            let Some(chunk) = chunk else { break; };
                            match chunk {
                                Ok(chunk) => {
                                    if usage_stream {
                                        buffer.push_str(&String::from_utf8_lossy(&chunk));
                                        while let Some(index) = buffer.find('\n') {
                                            let line = buffer[..index].trim().to_owned();
                                            buffer.drain(..=index);
                                            if line.is_empty() {
                                                continue;
                                            }
                                            let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else { continue; };
                                            match value.get("type").and_then(serde_json::Value::as_str) {
                                                Some("audio") => {
                                                    if let Some(data) = value.get("data").and_then(serde_json::Value::as_str)
                                                        && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data)
                                                    {
                                                        yield Bytes::from(bytes);
                                                    }
                                                }
                                                Some("usage") => {
                                                    if let Some(usage) = value.get("usage").cloned()
                                                        && let Ok(report) = serde_json::from_value::<sap_telemetry::ModelUsageReport>(usage)
                                                    {
                                                        if let Some(call) = upstream_call.as_mut() {
                                                            call.suppress_report_measurement();
                                                        }
                                                        sap_telemetry::model_call::record_reported_usage_with_attribution(
                                                            &report,
                                                            attribution.clone(),
                                                        );
                                                    }
                                                }
                                                _ => {}
                                            }
                                        }
                                    } else {
                                        yield chunk;
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                    }
                }
                if let Some(call) = upstream_call.take() {
                    call.success(None);
                }
            },
        );
        Ok(TtsStream {
            request_id: id,
            stream,
        })
    }
}

#[utoipa::path(
    post,
    path = "/v1/tts/stream",
    operation_id = "streamTts",
    tag = "tts",
    summary = "Synthesize speech",
    request_body = TtsRequest,
    responses((status = 202, description = "Successful response", body = inline(crate::wire::BinaryBody), content_type = "audio/wav"))
)]
pub(crate) async fn tts_stream(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Json(request): Json<TtsRequest>,
) -> Result<Response, ApiError> {
    caller.require(Action::TtsUse)?;
    let owner = caller.owner()?;
    let tts = state
        .tts
        .as_ref()
        .ok_or_else(|| ApiError::Unavailable("TTS is not configured".into()))?;
    let user_ref = caller.user_ref().map(str::to_owned);
    let characters = request.text.chars().count();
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
            &request.text,
            request.language.as_deref(),
            request.voice.as_deref(),
        )
        .await
        .map_err(|error| match error {
            TtsError::BadRequest(message) | TtsError::Unavailable(message) => {
                ApiError::BadRequest(message)
            }
            TtsError::Store(error) => ApiError::from(error),
        })?;
    let result = record_tts_network(
        &state,
        owner,
        user_ref.as_deref(),
        tts,
        &request.text,
        result,
    )
    .await;
    let result = record_tts_network(
        &state,
        owner,
        user_ref.as_deref(),
        tts,
        &request.text,
        result,
    )
    .await;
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
            .resource("speech_request", result.request_id),
        )
        .await?;
    reservation.commit().await?;
    Ok(tts_response(result))
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateTtsResource {
    #[serde(default)]
    grant: Option<crate::grants::NewGrant>,
}

#[utoipa::path(
    post,
    path = "/v1/tts/requests",
    operation_id = "createTtsResource",
    tag = "tts",
    summary = "Create a grant-addressable TTS request",
    params(crate::wire::IdempotencyKeyHeader),
    request_body = CreateTtsResource,
    responses((status = 200, description = "Successful response", body = crate::wire::CreatedTtsResource))
)]
pub(crate) async fn create_tts_resource(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    caller.require(Action::TtsUse)?;
    let owner = caller.owner()?;
    let key = crate::idempotency::key(&headers)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let fingerprint = crate::idempotency::fingerprint(&body);
    crate::idempotency::precheck(
        &state.store,
        owner,
        "tts.requests.create",
        key.as_deref(),
        &fingerprint,
    )
    .await?;
    let request: CreateTtsResource = crate::idempotency::parse_json(&headers, &body)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let prepared_grant = request
        .grant
        .as_ref()
        .map(|request_grant| crate::grants::prepare_tts_grant(&caller, request_grant))
        .transpose()?;
    let tts_user_ref = prepared_grant
        .as_ref()
        .map(|grant| grant.user_ref.clone())
        .or_else(|| caller.user_ref().map(str::to_owned));
    let id = Uuid::now_v7();
    let Some(key) = key else {
        state
            .store
            .create_tts_request_for_user(owner, id, tts_user_ref.as_deref())
            .await?;
        let mut body = json!({"id": id});
        if let (Some(prepared), Some(request_grant)) = (prepared_grant, &request.grant) {
            let (grant_id, token) =
                match crate::grants::insert_tts_grant(&state, prepared, id).await {
                    Ok(grant) => grant,
                    Err(error) => {
                        let _ = state.store.delete_tts_request(owner, id).await;
                        return Err(error);
                    }
                };
            body["grant"] =
                json!({"id": grant_id, "token": token, "user_ref": request_grant.user_ref});
        }
        return Ok(Json(body).into_response());
    };
    let result = state
        .store
        .idempotent(owner, "tts.requests.create", &key, &fingerprint, |tx| {
            let tts_user_ref = tts_user_ref.clone();
            Box::pin(async move {
                sap_store::create_tts_request_with_user_ref_tx(
                    tx,
                    owner,
                    id,
                    tts_user_ref.as_deref(),
                )
                .await?;
                let mut response = json!({"id": id});
                if let Some(grant) = &prepared_grant {
                    let created = sap_store::create_resource_grant_tx(
                        tx,
                        grant.id,
                        grant.owner,
                        ResourceKind::TtsRequest,
                        id,
                        &grant.user_ref,
                        &grant.role,
                        &grant.scopes,
                        &grant.secret_hash,
                        grant.ttl_seconds,
                    )
                    .await?;
                    if !created {
                        return Err(sap_store::StoreError::NotFound(
                            "TTS request not found".into(),
                        ));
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
        .await?;
    crate::idempotency::json_response(result.status, result.body)
}

#[utoipa::path(
    post,
    path = "/v1/tts/requests/{request_id}/grants",
    operation_id = "createTtsGrant",
    tag = "grants",
    summary = "Create a TTS request grant",
    params(("request_id" = Uuid, Path), crate::wire::IdempotencyKeyHeader),
    request_body = crate::grants::NewGrant,
    responses((status = 200, description = "Successful response", body = crate::wire::CreatedGrant))
)]
pub(crate) async fn create_tts_grant(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(request_id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    if caller.grant().is_some() {
        return Err(ApiError::Forbidden);
    }
    let key = crate::idempotency::key(&headers)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let fingerprint = crate::idempotency::fingerprint_path(
        &format!("/v1/tts/requests/{request_id}/grants"),
        &body,
    );
    let owner = caller.owner()?;
    crate::idempotency::precheck(
        &state.store,
        owner,
        "tts.grants.create",
        key.as_deref(),
        &fingerprint,
    )
    .await?;
    let request: crate::grants::NewGrant = crate::idempotency::parse_json(&headers, &body)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let prepared = crate::grants::prepare_tts_grant(&caller, &request)?;
    if !state.store.tts_request_owned(owner, request_id).await? {
        return Err(ApiError::NotFound("TTS request not found".into()));
    }
    let Some(key) = key else {
        let (grant_id, token) =
            crate::grants::insert_tts_grant(&state, prepared, request_id).await?;
        return Ok(
            Json(json!({"id": grant_id, "token": token, "user_ref": request.user_ref}))
                .into_response(),
        );
    };
    let result = state
        .store
        .idempotent(owner, "tts.grants.create", &key, &fingerprint, |tx| {
            Box::pin(async move {
                let created = sap_store::create_resource_grant_tx(
                    tx,
                    prepared.id,
                    prepared.owner,
                    ResourceKind::TtsRequest,
                    request_id,
                    &prepared.user_ref,
                    &prepared.role,
                    &prepared.scopes,
                    &prepared.secret_hash,
                    prepared.ttl_seconds,
                )
                .await?;
                if !created {
                    return Err(sap_store::StoreError::NotFound(
                        "TTS request not found".into(),
                    ));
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
    post,
    path = "/v1/tts/requests/{request_id}/stream",
    operation_id = "streamExistingTts",
    tag = "tts",
    summary = "Synthesize speech for an existing TTS request",
    params(("request_id" = Uuid, Path)),
    request_body = TtsRequest,
    responses((status = 202, description = "Successful response", body = inline(crate::wire::BinaryBody), content_type = "audio/wav"))
)]
pub(crate) async fn tts_stream_existing(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(request_id): Path<Uuid>,
    Json(request): Json<TtsRequest>,
) -> Result<Response, ApiError> {
    caller.require_resource(Action::TtsUse, ResourceKind::TtsRequest, request_id)?;
    let owner = caller.owner()?;
    if !state.store.tts_request_owned(owner, request_id).await? {
        return Err(ApiError::NotFound("TTS request not found".into()));
    }
    let tts = state
        .tts
        .as_ref()
        .ok_or_else(|| ApiError::Unavailable("TTS is not configured".into()))?;
    let user_ref = caller.user_ref().map(str::to_owned);
    let characters = request.text.chars().count();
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
        .start_existing_for_user(
            &state.store,
            owner,
            request_id,
            user_ref.as_deref(),
            &request.text,
            request.language.as_deref(),
            request.voice.as_deref(),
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
            .resource("speech_request", result.request_id),
        )
        .await?;
    reservation.commit().await?;
    Ok(tts_response(result))
}

#[allow(clippy::too_many_arguments)]
async fn record_tts_network(
    state: &AppState,
    owner: ResourceOwner,
    user_ref: Option<&str>,
    tts: &TtsService,
    text: &str,
    mut result: TtsStream,
) -> TtsStream {
    let url = tts
        .primary_url()
        .or_else(|| tts.fallback_url())
        .unwrap_or("");
    let class = state.audio_stores.classifier().classify_url(url);
    let base_key = format!("network:model_call:tts:{}", result.request_id);
    crate::metering::record_network_quality(
        &state.store,
        owner,
        "model_call",
        sap_domain::NetworkDirection::Out,
        class,
        text.len() as u64 + 256,
        Some(url),
        user_ref,
        None,
        None,
        None,
        None,
        None,
        format!("{base_key}:out"),
        sap_domain::UsageQuality::Estimated,
    )
    .await;
    result.stream = crate::metering::metered_network_stream(
        result.stream,
        state.store.clone(),
        owner,
        "model_call",
        sap_domain::NetworkDirection::In,
        class,
        Some(url.to_owned()),
        user_ref.map(str::to_owned),
        None,
        format!("{base_key}:in"),
    );
    result
}

pub(crate) fn tts_response(result: TtsStream) -> Response {
    let mut response = Response::new(Body::from_stream(result.stream));
    *response.status_mut() = StatusCode::ACCEPTED;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/wav"));
    response.headers_mut().insert(
        "x-tts-request-id",
        HeaderValue::from_str(&result.request_id.to_string())
            .expect("uuid is a valid header value"),
    );
    response
}

#[utoipa::path(
    post,
    path = "/v1/tts/stream/{request_id}/cancel",
    operation_id = "cancelTts",
    tag = "tts",
    summary = "Cancel synthesis",
    params(("request_id" = Uuid, Path)),
    responses((status = 204, description = "No content"))
)]
pub(crate) async fn cancel_tts(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(request_id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    caller.require_resource(Action::TtsUse, ResourceKind::TtsRequest, request_id)?;
    let owner = caller.owner()?;
    if state.store.cancel_tts_request(owner, request_id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::NotFound("TTS request not found".into()))
    }
}

/// Listens for Postgres cancellation notifications and fans them out in-process.
pub async fn listen_cancellations(database_url: String, sender: broadcast::Sender<Uuid>) {
    loop {
        match sqlx::postgres::PgListener::connect(&database_url).await {
            Ok(mut listener) => {
                if let Err(error) = listener.listen("tts_cancel").await {
                    tracing::error!(%error, "TTS cancellation listen failed");
                } else {
                    while let Ok(notification) = listener.recv().await {
                        if let Ok(id) = notification.payload().parse::<Uuid>() {
                            let _ = sender.send(id);
                        }
                    }
                }
            }
            Err(error) => tracing::error!(%error, "TTS cancellation listener connect failed"),
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
}
