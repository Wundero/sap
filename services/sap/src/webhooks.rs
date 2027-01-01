use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use hmac::{Hmac, KeyInit, Mac};
use sap_domain::{NetworkClassifier, NetworkDirection};
use sap_store::{ClaimedDelivery, ClaimedVerification, Store};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{Action, AuthCaller};
use crate::wire::CreateWebhookEndpoint;

type HmacSha256 = Hmac<Sha256>;

#[derive(Deserialize, Default, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct DeliveryQuery {
    #[serde(default)]
    pub endpoint_id: Option<Uuid>,
}

#[utoipa::path(
    post,
    path = "/v1/webhook-endpoints",
    operation_id = "createWebhookEndpoint",
    tag = "webhooks",
    summary = "Create a webhook destination",
    params(crate::wire::IdempotencyKeyHeader),
    request_body = CreateWebhookEndpoint,
    responses((status = 201, description = "Successful response", body = crate::wire::CreatedWebhookEndpoint))
)]
pub(crate) async fn create_endpoint(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    caller.require(Action::WebhooksManage)?;
    let owner = caller.owner()?;
    let key = crate::idempotency::key(&headers)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let fingerprint = crate::idempotency::fingerprint(&body);
    crate::idempotency::precheck(
        &state.store,
        owner,
        "webhooks.create_endpoint",
        key.as_deref(),
        &fingerprint,
    )
    .await?;
    let request: CreateWebhookEndpoint = crate::idempotency::parse_json(&headers, &body)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    validate_endpoint_url(&request.url)?;
    let event_types: Vec<String> = request
        .event_types
        .iter()
        .map(|event_type| event_type.as_str().to_owned())
        .collect();
    let id = Uuid::now_v7();
    let secret = new_secret();
    let Some(key) = key else {
        let endpoint = state
            .store
            .create_webhook_endpoint(owner, id, &request.url, &event_types, &secret)
            .await?;
        return Ok((
            StatusCode::CREATED,
            Json(json!({
                "id": endpoint.id,
                "url": endpoint.url,
                "event_types": endpoint.event_types,
                "status": endpoint.status,
                "secret": secret,
            })),
        )
            .into_response());
    };

    let encrypted = state.store.encrypt_webhook_secret(&secret)?;
    let result = state
        .store
        .idempotent(
            owner,
            "webhooks.create_endpoint",
            &key,
            &fingerprint,
            |tx| {
                Box::pin(async move {
                    sap_store::create_webhook_endpoint_tx(
                        tx,
                        owner,
                        id,
                        &request.url,
                        &event_types,
                        &encrypted,
                    )
                    .await?;
                    let body = serde_json::to_vec(&json!({
                        "id": id,
                        "url": request.url,
                        "event_types": event_types,
                        "status": "pending",
                        "secret": secret,
                    }))
                    .map_err(|error| sap_store::StoreError::InvalidData(error.to_string()))?;
                    Ok((StatusCode::CREATED.as_u16(), body))
                })
            },
        )
        .await?;
    json_bytes_response(result.status, result.body)
}

fn json_bytes_response(status: u16, body: Vec<u8>) -> Result<Response, ApiError> {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() =
        StatusCode::from_u16(status).map_err(|error| ApiError::Internal(error.to_string()))?;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    Ok(response)
}

#[utoipa::path(
    get,
    path = "/v1/webhook-endpoints",
    operation_id = "listWebhookEndpoints",
    tag = "webhooks",
    summary = "List webhook destinations",
    responses((status = 200, description = "Successful response", body = crate::wire::WebhookEndpointList))
)]
pub(crate) async fn list_endpoints(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
) -> Result<Json<Value>, ApiError> {
    caller.require(Action::WebhooksManage)?;
    let owner = caller.owner()?;
    let endpoints = state.store.list_webhook_endpoints(owner).await?;
    Ok(Json(json!(
        endpoints
            .into_iter()
            .map(|endpoint| json!({
                "id": endpoint.id,
                "url": endpoint.url,
                "event_types": endpoint.event_types,
                "status": endpoint.status,
            }))
            .collect::<Vec<_>>()
    )))
}

#[utoipa::path(
    delete,
    path = "/v1/webhook-endpoints/{endpoint_id}",
    operation_id = "deleteWebhookEndpoint",
    tag = "webhooks",
    summary = "Delete a webhook destination",
    params(("endpoint_id" = Uuid, Path)),
    responses((status = 204, description = "No content"))
)]
pub(crate) async fn delete_endpoint(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    caller.require(Action::WebhooksManage)?;
    let owner = caller.owner()?;
    if state.store.delete_webhook_endpoint(owner, id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::NotFound("webhook endpoint not found".into()))
    }
}

#[utoipa::path(
    post,
    path = "/v1/webhook-endpoints/{endpoint_id}/verify",
    operation_id = "verifyWebhookEndpoint",
    tag = "webhooks",
    summary = "Send an endpoint verification challenge",
    params(("endpoint_id" = Uuid, Path), crate::wire::IdempotencyKeyHeader),
    responses((status = 202, description = "Successful response", body = crate::wire::VerifiedWebhookEndpoint))
)]
pub(crate) async fn verify_endpoint(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    caller.require(Action::WebhooksManage)?;
    let owner = caller.owner()?;
    let key = crate::idempotency::key(&headers)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let fingerprint =
        crate::idempotency::fingerprint_path(&format!("/v1/webhook-endpoints/{id}/verify"), b"");
    crate::idempotency::precheck(
        &state.store,
        owner,
        "webhooks.verify_endpoint",
        key.as_deref(),
        &fingerprint,
    )
    .await?;
    let challenge = Uuid::new_v4().simple().to_string();
    let dns_token = format!("sap-verify-{}", Uuid::new_v4().simple());
    let required = dns_verification_required();
    let Some(key) = key else {
        let Some(url) = state
            .store
            .verify_webhook_endpoint(owner, id, &challenge, &dns_token)
            .await?
        else {
            return Err(ApiError::Conflict(
                "endpoint does not exist or is not pending verification".into(),
            ));
        };
        let body = verification_body(&url, &dns_token, required)?;
        return crate::idempotency::json_response(StatusCode::ACCEPTED.as_u16(), body);
    };
    let result = state
        .store
        .idempotent(
            owner,
            "webhooks.verify_endpoint",
            &key,
            &fingerprint,
            |tx| {
                Box::pin(async move {
                    let Some(url) = sap_store::verify_webhook_endpoint_tx(
                        tx, owner, id, &challenge, &dns_token,
                    )
                    .await?
                    else {
                        return Err(sap_store::StoreError::Conflict(
                            "endpoint does not exist or is not pending verification".into(),
                        ));
                    };
                    let body = verification_body(&url, &dns_token, required)?;
                    Ok((StatusCode::ACCEPTED.as_u16(), body))
                })
            },
        )
        .await?;
    crate::idempotency::json_response(result.status, result.body)
}

fn verification_body(
    url: &str,
    dns_token: &str,
    required: bool,
) -> Result<Vec<u8>, sap_store::StoreError> {
    let host = reqwest::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .ok_or_else(|| {
            sap_store::StoreError::InvalidData("stored webhook URL has no host".into())
        })?;
    serde_json::to_vec(&json!({
        "dns_challenge": {
            "name": format!("_sap-verification.{host}."),
            "value": dns_token,
            "required": required,
        }
    }))
    .map_err(|error| sap_store::StoreError::InvalidData(error.to_string()))
}

#[utoipa::path(
    post,
    path = "/v1/webhook-endpoints/{endpoint_id}/rotate-secret",
    operation_id = "rotateWebhookSecret",
    tag = "webhooks",
    summary = "Rotate a destination signing secret",
    params(("endpoint_id" = Uuid, Path), crate::wire::IdempotencyKeyHeader),
    responses((status = 200, description = "Successful response", body = crate::wire::RotateWebhookSecretResult))
)]
pub(crate) async fn rotate_secret(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    caller.require(Action::WebhooksManage)?;
    let owner = caller.owner()?;
    let key = crate::idempotency::key(&headers)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let fingerprint = crate::idempotency::fingerprint_path(
        &format!("/v1/webhook-endpoints/{id}/rotate-secret"),
        b"",
    );
    crate::idempotency::precheck(
        &state.store,
        owner,
        "webhooks.rotate_secret",
        key.as_deref(),
        &fingerprint,
    )
    .await?;
    let secret = new_secret();
    let Some(key) = key else {
        if state
            .store
            .rotate_webhook_secret(owner, id, &secret)
            .await?
        {
            return Ok(
                Json(json!({"secret": secret, "previous_secret_expires_in": 86400}))
                    .into_response(),
            );
        }
        return Err(ApiError::NotFound("webhook endpoint not found".into()));
    };
    let encrypted = state.store.encrypt_webhook_secret(&secret)?;
    let result = state
        .store
        .idempotent(owner, "webhooks.rotate_secret", &key, &fingerprint, |tx| {
            Box::pin(async move {
                if !sap_store::rotate_webhook_secret_tx(tx, owner, id, &encrypted).await? {
                    return Err(sap_store::StoreError::NotFound(
                        "webhook endpoint not found".into(),
                    ));
                }
                let body = serde_json::to_vec(
                    &json!({"secret": secret, "previous_secret_expires_in": 86400}),
                )
                .map_err(|error| sap_store::StoreError::InvalidData(error.to_string()))?;
                Ok((StatusCode::OK.as_u16(), body))
            })
        })
        .await?;
    crate::idempotency::json_response(result.status, result.body)
}

#[utoipa::path(
    get,
    path = "/v1/webhook-deliveries",
    operation_id = "listWebhookDeliveries",
    tag = "webhooks",
    summary = "List recent webhook deliveries",
    params(DeliveryQuery),
    responses((status = 200, description = "Successful response", body = crate::wire::WebhookDeliveryList))
)]
pub(crate) async fn list_deliveries(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<DeliveryQuery>,
) -> Result<Json<Value>, ApiError> {
    caller.require(Action::WebhooksManage)?;
    let owner = caller.owner()?;
    let deliveries = state
        .store
        .list_webhook_deliveries(owner, query.endpoint_id)
        .await?;
    Ok(Json(json!(
        deliveries
            .into_iter()
            .map(|delivery| json!({
                "id": delivery.id,
                "event_id": delivery.event_id,
                "event_type": delivery.event_type,
                "endpoint_id": delivery.endpoint_id,
                "status": delivery.status,
                "attempts": delivery.attempts,
                "last_status": delivery.last_status,
                "last_error": delivery.last_error,
            }))
            .collect::<Vec<_>>()
    )))
}

#[utoipa::path(
    post,
    path = "/v1/webhook-deliveries/{delivery_id}/redeliver",
    operation_id = "redeliverWebhook",
    tag = "webhooks",
    summary = "Create a fresh delivery for an event",
    params(("delivery_id" = Uuid, Path), crate::wire::IdempotencyKeyHeader),
    responses((status = 202, description = "Successful response", body = crate::wire::RedeliveredWebhook))
)]
pub(crate) async fn redeliver(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    caller.require(Action::WebhooksManage)?;
    let owner = caller.owner()?;
    let key = crate::idempotency::key(&headers)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let fingerprint = crate::idempotency::fingerprint_path(
        &format!("/v1/webhook-deliveries/{id}/redeliver"),
        b"",
    );
    crate::idempotency::precheck(
        &state.store,
        owner,
        "webhooks.redeliver",
        key.as_deref(),
        &fingerprint,
    )
    .await?;
    let Some(key) = key else {
        if let Some(new_id) = state.store.redeliver_webhook(owner, id).await? {
            return Ok((StatusCode::ACCEPTED, Json(json!({"id": new_id}))).into_response());
        }
        return Err(ApiError::NotFound(
            "delivery or active endpoint not found".into(),
        ));
    };
    let result = state
        .store
        .idempotent(owner, "webhooks.redeliver", &key, &fingerprint, |tx| {
            Box::pin(async move {
                let new_id = sap_store::redeliver_webhook_tx(tx, owner, id)
                    .await?
                    .ok_or_else(|| {
                        sap_store::StoreError::NotFound(
                            "delivery or active endpoint not found".into(),
                        )
                    })?;
                let body = serde_json::to_vec(&json!({"id": new_id}))
                    .map_err(|error| sap_store::StoreError::InvalidData(error.to_string()))?;
                Ok((StatusCode::ACCEPTED.as_u16(), body))
            })
        })
        .await?;
    crate::idempotency::json_response(result.status, result.body)
}

fn new_secret() -> String {
    format!(
        "sapwhsec_{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    )
}

fn validate_endpoint_url(value: &str) -> Result<(), ApiError> {
    let url = reqwest::Url::parse(value)
        .map_err(|_| ApiError::BadRequest("webhook url must be a valid URL".into()))?;
    if url.scheme() != "https" {
        return Err(ApiError::BadRequest("webhook url must use https".into()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ApiError::BadRequest(
            "webhook url must not contain credentials".into(),
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| ApiError::BadRequest("webhook url must include a host".into()))?;
    if host.parse::<IpAddr>().is_ok_and(|ip| !is_public(ip)) {
        return Err(ApiError::BadRequest(
            "webhook url must use a public destination".into(),
        ));
    }
    Ok(())
}

fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => is_public_v6(ip),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    !(ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_multicast()
        || ip.is_unspecified()
        || octets[0] == 0
        || (octets[0] == 100 && (64..=127).contains(&octets[1]))
        || (octets[0] == 198 && (octets[1] == 18 || octets[1] == 19))
        || ip.octets()[0] >= 240)
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_public_v4(mapped);
    }
    let segments = ip.segments();
    let first = segments[0];
    let nat64 = first == 0x0064 && segments[1] == 0xff9b && segments[2] == 0 && segments[3] == 0;
    let six_to_four = first == 0x2002;
    let teredo = first == 0x2001 && segments[1] == 0x0000;
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (first & 0xfe00) == 0xfc00
        || (first & 0xffc0) == 0xfe80
        || (first == 0x2001 && segments[1] == 0x0db8)
        || first == 0
        || nat64
        || six_to_four
        || teredo)
}

/// Response returned by a webhook transport.
#[doc(hidden)]
#[derive(Debug)]
pub struct WebhookResponse {
    /// HTTP status code.
    pub status: u16,
    /// Response body bytes.
    pub body: Vec<u8>,
    /// Parsed `Retry-After` delay, if any.
    pub retry_after: Option<Duration>,
}

/// Injectable outbound transport used by the webhook worker.
///
/// The production implementation enforces public HTTPS destinations and
/// rejects redirects. Integration tests inject a local transport; there is no
/// environment or configuration switch for this seam.
#[doc(hidden)]
#[async_trait]
#[allow(clippy::double_must_use)] // async_trait adds `#[must_use]` to boxed futures
pub trait WebhookTransport: Send + Sync {
    /// Sends a JSON POST request to `url` with `headers`.
    async fn post_json(
        &self,
        url: &str,
        body: &[u8],
        headers: &[(&str, String)],
    ) -> Result<WebhookResponse, String>;
}

struct PublicHttpsTransport;

#[async_trait]
impl WebhookTransport for PublicHttpsTransport {
    async fn post_json(
        &self,
        url: &str,
        body: &[u8],
        headers: &[(&str, String)],
    ) -> Result<WebhookResponse, String> {
        post_json(url, body, headers).await
    }
}

async fn post_json(
    url: &str,
    body: &[u8],
    headers: &[(&str, String)],
) -> Result<WebhookResponse, String> {
    let parsed = reqwest::Url::parse(url).map_err(|error| error.to_string())?;
    if parsed.scheme() != "https" {
        return Err("destination is not https".into());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "destination has no host".to_owned())?;
    let port = parsed.port_or_known_default().unwrap_or(443);
    let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|error| format!("dns lookup failed: {error}"))?
        .collect();
    if addresses.is_empty() {
        return Err("dns lookup returned no addresses".into());
    }
    if addresses.iter().any(|address| !is_public(address.ip())) {
        return Err("destination resolves to a non-public address".into());
    }
    let address = addresses[0];
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .no_proxy()
        .resolve(host, address)
        .build()
        .map_err(|error| error.to_string())?;
    let mut request = client
        .post(parsed)
        .header(header::CONTENT_TYPE, "application/json");
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    let mut response = request
        .body(body.to_vec())
        .send()
        .await
        .map_err(|error| error.to_string())?;
    let status = response.status().as_u16();
    let retry_after = response
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .map(Duration::from_secs);
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| error.to_string())? {
        if bytes.len() + chunk.len() > 65_536 {
            return Err("response body exceeds 64 KiB".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(WebhookResponse {
        status,
        body: bytes,
        retry_after,
    })
}

fn signature_header(secrets: &[String], body: &[u8]) -> String {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let mut signed = format!("{timestamp}.").into_bytes();
    signed.extend_from_slice(body);
    let mut value = format!("t={timestamp}");
    for secret in secrets {
        let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key");
        mac.update(&signed);
        value.push_str(",v1=");
        for byte in mac.finalize().into_bytes() {
            value.push_str(&format!("{byte:02x}"));
        }
    }
    value
}

async fn send_signed(
    transport: &dyn WebhookTransport,
    url: &str,
    event_id: Uuid,
    delivery_id: Option<Uuid>,
    event_type: &str,
    body: &[u8],
    secrets: &[String],
) -> Result<WebhookResponse, String> {
    let signature = signature_header(secrets, body);
    let mut headers = vec![
        ("sap-event-id", event_id.to_string()),
        ("sap-event-type", event_type.to_owned()),
        ("sap-signature", signature),
    ];
    if let Some(delivery_id) = delivery_id {
        headers.push(("sap-delivery-id", delivery_id.to_string()));
    }
    transport.post_json(url, body, &headers).await
}

fn dns_verification_required() -> bool {
    std::env::var("SAP_WEBHOOK_REQUIRE_DNS_CHALLENGE")
        .is_ok_and(|value| matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

async fn dns_record_matches(url: &str, token: &str) -> Result<bool, String> {
    let host = reqwest::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .ok_or_else(|| "destination has no host".to_owned())?;
    let name = format!("_sap-verification.{host}.");
    let resolver = hickory_resolver::TokioResolver::builder_tokio()
        .map_err(|error| error.to_string())?
        .build()
        .map_err(|error| error.to_string())?;
    let records = resolver
        .txt_lookup(name)
        .await
        .map_err(|error| error.to_string())?;
    Ok(records.answers().iter().any(|record| {
        let hickory_resolver::proto::rr::RData::TXT(txt) = &record.data else {
            return false;
        };
        let value: Vec<u8> = txt
            .txt_data
            .iter()
            .flat_map(|part| part.iter().copied())
            .collect();
        String::from_utf8_lossy(&value) == token
    }))
}

async fn deliver_verification(
    store: &Store,
    item: ClaimedVerification,
    transport: &dyn WebhookTransport,
    classifier: &NetworkClassifier,
) {
    if dns_verification_required() {
        let Some(token) = item.dns_token.as_deref() else {
            let _ = store
                .fail_webhook_verification(item.endpoint_id, "DNS challenge is missing")
                .await;
            return;
        };
        match dns_record_matches(&item.url, token).await {
            Ok(true) => {}
            Ok(false) => {
                let _ = store
                    .fail_webhook_verification(item.endpoint_id, "DNS TXT challenge is missing")
                    .await;
                return;
            }
            Err(error) => {
                let _ = store
                    .fail_webhook_verification(
                        item.endpoint_id,
                        &format!("DNS lookup failed: {error}"),
                    )
                    .await;
                return;
            }
        }
    }
    let event_id = Uuid::now_v7();
    let body = serde_json::to_vec(&json!({
        "id": event_id,
        "type": "webhook.endpoint.verification",
        "createdAt": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "data": {"challenge": item.challenge},
    }))
    .expect("verification payload serializes");
    let result = send_signed(
        transport,
        &item.url,
        event_id,
        None,
        "webhook.endpoint.verification",
        &body,
        &item.secrets,
    )
    .await;
    record_webhook_network(
        store,
        classifier,
        item.tenant_id,
        Some(item.app_id),
        &item.url,
        "verification",
        None,
        &body,
        result
            .as_ref()
            .ok()
            .map(|response| response.body.as_slice()),
        format!("network:webhook:verify:{}:out", item.endpoint_id),
        format!("network:webhook:verify:{}:in", item.endpoint_id),
    )
    .await;
    match result {
        Ok(response) if (200..300).contains(&response.status) => {
            let echoed = serde_json::from_slice::<Value>(&response.body)
                .ok()
                .and_then(|value| {
                    value
                        .get("challenge")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                });
            if echoed.as_deref() == Some(item.challenge.as_str()) {
                if let Err(error) = store.complete_webhook_verification(item.endpoint_id).await {
                    tracing::error!(%error, "failed to complete webhook verification");
                }
            } else if let Err(error) = store
                .fail_webhook_verification(item.endpoint_id, "challenge was not echoed")
                .await
            {
                tracing::error!(%error, "failed to record webhook verification failure");
            }
        }
        Ok(response) => {
            if let Err(error) = store
                .fail_webhook_verification(
                    item.endpoint_id,
                    &format!("verification returned HTTP {}", response.status),
                )
                .await
            {
                tracing::error!(%error, "failed to record webhook verification failure");
            }
        }
        Err(error) => {
            if let Err(store_error) = store
                .fail_webhook_verification(item.endpoint_id, &error)
                .await
            {
                tracing::error!(%store_error, "failed to record webhook verification failure");
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn record_webhook_network(
    store: &Store,
    classifier: &NetworkClassifier,
    tenant_id: Uuid,
    app_id: Option<Uuid>,
    url: &str,
    delivery: &str,
    delivery_id: Option<Uuid>,
    request_body: &[u8],
    response_body: Option<&[u8]>,
    out_key: String,
    in_key: String,
) {
    let Some(app_id) = app_id else {
        return;
    };
    let class = classifier.classify_url(url);
    let owner = crate::metering::owner_from_ids(tenant_id, app_id);
    let base = delivery_id.unwrap_or_else(Uuid::now_v7);
    let out_key = if delivery_id.is_some() {
        format!("network:webhook:{base}:{delivery}:out")
    } else {
        format!("network:webhook:{delivery}:{out_key}:{base}")
    };
    let in_key = if delivery_id.is_some() {
        format!("network:webhook:{base}:{delivery}:in")
    } else {
        format!("network:webhook:{delivery}:{in_key}:{base}")
    };
    crate::metering::record_network(
        store,
        owner,
        "webhook",
        NetworkDirection::Out,
        class,
        request_body.len() as u64,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        out_key,
    )
    .await;
    if let Some(response_body) = response_body {
        crate::metering::record_network(
            store,
            owner,
            "webhook",
            NetworkDirection::In,
            class,
            response_body.len() as u64,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            in_key,
        )
        .await;
    }
}

async fn deliver_event(
    store: &Store,
    item: ClaimedDelivery,
    transport: &dyn WebhookTransport,
    classifier: &NetworkClassifier,
) {
    let body = serde_json::to_vec(&json!({
        "id": item.event_id,
        "type": item.event_type,
        "createdAt": item.created_at,
        "data": item.data,
    }))
    .expect("event payload serializes");
    let result = send_signed(
        transport,
        &item.url,
        item.event_id,
        Some(item.id),
        &item.event_type,
        &body,
        &item.secrets,
    )
    .await;
    record_webhook_network(
        store,
        classifier,
        item.tenant_id,
        item.app_id,
        &item.url,
        "attempt",
        Some(item.id),
        &body,
        result
            .as_ref()
            .ok()
            .map(|response| response.body.as_slice()),
        format!("network:webhook:{}:{}:out", item.id, item.attempts),
        format!("network:webhook:{}:{}:in", item.id, item.attempts),
    )
    .await;
    match result {
        Ok(response) if (200..300).contains(&response.status) => {
            if let Err(error) = store
                .succeed_webhook_delivery(item.id, response.status)
                .await
            {
                tracing::error!(%error, "failed to record webhook delivery");
            }
        }
        Ok(response) => {
            if let Err(error) = store
                .fail_webhook_delivery(
                    item.id,
                    Some(response.status),
                    &format!("receiver returned HTTP {}", response.status),
                    response.retry_after,
                )
                .await
            {
                tracing::error!(%error, "failed to record webhook delivery");
            }
        }
        Err(error) => {
            if let Err(store_error) = store
                .fail_webhook_delivery(item.id, None, &error, None)
                .await
            {
                tracing::error!(%store_error, "failed to record webhook delivery");
            }
        }
    }
}

async fn process_once_with_classifier(
    store: &Store,
    transport: &dyn WebhookTransport,
    classifier: &NetworkClassifier,
) -> bool {
    let mut worked = false;
    match store.claim_webhook_verification().await {
        Ok(Some(item)) => {
            worked = true;
            deliver_verification(store, item, transport, classifier).await;
        }
        Ok(None) => {}
        Err(error) => tracing::error!(%error, "failed to claim webhook verification"),
    }
    match store.claim_webhook_delivery().await {
        Ok(Some(item)) => {
            worked = true;
            deliver_event(store, item, transport, classifier).await;
        }
        Ok(None) => {}
        Err(error) => tracing::error!(%error, "failed to claim webhook delivery"),
    }
    worked
}

/// Processes one round of pending webhook work with an injected transport.
///
/// Test-only seam; production `run_worker` always uses the public HTTPS transport.
#[doc(hidden)]
pub async fn process_once_with_transport(store: &Store, transport: &dyn WebhookTransport) -> bool {
    process_once_with_classifier(store, transport, &NetworkClassifier::default()).await
}

/// Runs endpoint verification and event delivery until shutdown drains.
pub async fn run_worker(
    store: Store,
    classifier: NetworkClassifier,
    shutdown: crate::shutdown::Shutdown,
) {
    let transport = PublicHttpsTransport;
    let mut drain = shutdown.subscribe();
    loop {
        if drain.borrow().is_some() {
            return;
        }
        if !process_once_with_classifier(&store, &transport, &classifier).await {
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(1)) => {}
                () = crate::shutdown::wait_for_drain(&mut drain) => return,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_public;

    #[test]
    fn rejects_embedded_and_transition_ipv6_ranges() {
        for address in [
            "64:ff9b::192.0.2.1",
            "2002:c000:0201::1",
            "2001:0000:4136:e378:8000:63bf:3fff:fdd2",
            "::127.0.0.1",
            "::ffff:127.0.0.1",
            "::1",
            "fe80::1",
            "fc00::1",
        ] {
            let ip: std::net::IpAddr = address.parse().unwrap();
            assert!(!is_public(ip), "{address} must be rejected");
        }
        let public: std::net::IpAddr = "2606:4700:4700::1111".parse().unwrap();
        assert!(is_public(public));
    }
}
