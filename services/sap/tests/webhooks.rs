use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use hmac::{Hmac, KeyInit, Mac};
use hyper::server::conn::http1;
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use rustls::ServerConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use sqlx::Row;
use tokio_rustls::TlsAcceptor;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{ApiKeyId, AppId, AudioObject, AudioObjectId, DraftMode, ResourceOwner, TenantId};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, all_scopes, generate_api_key, hash_credential};
use sap_server::webhooks::{WebhookResponse, WebhookTransport, process_once_with_transport};
use sap_store::Store;
use serde_json::{Value, json};
use sha2::Sha256;

static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn setup() -> (Store, String, ResourceOwner, String) {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_sdk_test".into());
    let store = Store::connect_with_webhook_key(&url, Some([7; 32]))
        .await
        .unwrap();
    sqlx::query(
        "DELETE FROM webhook_deliveries; DELETE FROM webhook_events; \
         DELETE FROM webhook_endpoint_challenges; DELETE FROM webhook_endpoints",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tenant = TenantId::new();
    store
        .create_tenant(tenant, &format!("hook-tenant-{suffix}"))
        .await
        .unwrap();
    let app = AppId::new();
    let principal = store
        .create_app(app, tenant, &format!("hook-app-{suffix}"))
        .await
        .unwrap();
    let secret = generate_api_key("sapk_");
    let scopes: Vec<String> = all_scopes().into_iter().collect();
    store
        .create_api_key(
            ApiKeyId::new(),
            principal,
            &hash_credential(&secret),
            "member",
            &scopes,
            None,
        )
        .await
        .unwrap();
    let owner = ResourceOwner {
        tenant_id: tenant,
        app_id: app,
    };
    let helper = Arc::new(LocalAudioStore::new(
        std::env::temp_dir().join(format!("sap-hook-test-{suffix}")),
    ));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), helper as Arc<dyn AudioStore>)]);
    let router = api::router(api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        cluster: None,
        shutdown: Default::default(),
        store: store.clone(),
        auth: AuthService::new(store.clone(), AuthMode::Required),
        audio_stores: AudioStoreRegistry::new("local", stores).unwrap(),
        speaker_sources: Default::default(),
        embedder: None,
        live_transcriber: None,
        pipeline: None,
        tts: None,
        agent: None,
        acoustic_wake: None,
        models: None,
        compliance: Default::default(),
        scheduling: Default::default(),
        audit: Default::default(),
        settings: Default::default(),
        email: None,
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (store, secret, owner, format!("http://{address}"))
}

async fn create_job_input(store: &Store, owner: ResourceOwner, suffix: &str) -> AudioObjectId {
    let id = AudioObjectId::new();
    store
        .create_audio(
            owner,
            &AudioObject {
                id,
                destination: "local".into(),
                object_key: format!("hook/{suffix}"),
                media_type: "audio/wav".into(),
                size_bytes: 1,
            },
        )
        .await
        .unwrap();
    id
}

const RECEIVER_CA_PEM: &str = "-----BEGIN CERTIFICATE-----
MIIDKTCCAhGgAwIBAgIUITkT+s7UxS+G9DHm2GKmbiOTMoIwDQYJKoZIhvcNAQEL
BQAwGzEZMBcGA1UEAwwQU0FQIFRlc3QgUm9vdCBDQTAgFw0yNjEyMjQwODAwMjla
GA8yMTI2MTEzMDA4MDAyOVowGzEZMBcGA1UEAwwQU0FQIFRlc3QgUm9vdCBDQTCC
ASIwDQYJKoZIhvcNAQEBBQADggEPADCCAQoCggEBAKFo9dQRSEtXP6VyhSO1Cdv7
QjSUcWXhjieT9Grw6PTjBRELTOEu0if0j+V7vbMq7nAqmXhbLaqz32r0hupEjjZy
De7OF64dzHMKYjw9WlkV6jprcqlVWmvUNG3fQ/j/Sn8fDs2qau80NRqWm69ZTePR
qkYRod2hvkJ45xN+xWdbDuI5gjAGxYyw4Q6mbVggOFCufkWhgQi7OPI1dI3p3yA3
/Uk0B2FiAz3M6GEENSDr3Dg8pFJ6sUvOft+fKT5RBZ4yc1U41HRMgvsFXrMjjZfH
0CHUVoAdTAb7x4g+xL2TsO17OIObaq8W9Fga1y2O9u+BvNZl8Zo5VCETzxsfXzEC
AwEAAaNjMGEwDwYDVR0TAQH/BAUwAwEB/zAOBgNVHQ8BAf8EBAMCAQYwHQYDVR0O
BBYEFFNObhsA9vSdsvG7cIQJ6lmntVpsMB8GA1UdIwQYMBaAFFNObhsA9vSdsvG7
cIQJ6lmntVpsMA0GCSqGSIb3DQEBCwUAA4IBAQAwGWjvd1WOvW+YXlJFGm6AG0W9
AXPeeRYtTpZQk5Z2ysoTviaQjImUHamwUdUapG50Q2nUbaojcUjtJsdPpL8iqq6g
ChNrm2HXDqQxEmg2781vVX94n76DyaktgdxuGSfdmVFKBiPDj/ZSbVqjntbJ97IL
vgX6P6t09gU/lEzqVDgjOTSa05fb/5B0dUWZs0fZfoV25Z4b+9gyJYn9QkPZVygs
3qYWrzLL4Or5wUmKiy7PwmD5pK8Sm15L7CACLvJvjbPqMOj81UEzVyF55VrEuroF
qUhh5wo0IBSk9Ygo1vzWgmXG2XFWgLCBqHZPPCc4cP9ygUiyBVBB6OdwMzkQ
-----END CERTIFICATE-----";

const RECEIVER_CERT_PEM: &str = "-----BEGIN CERTIFICATE-----
MIIDUjCCAjqgAwIBAgIUSO8gpMQzQ3oJpuCylr7VRsIWILAwDQYJKoZIhvcNAQEL
BQAwGzEZMBcGA1UEAwwQU0FQIFRlc3QgUm9vdCBDQTAgFw0yNjEyMjQwODAwMjla
GA8yMTI2MTEzMDA4MDAyOVowFDESMBAGA1UEAwwJbG9jYWxob3N0MIIBIjANBgkq
hkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAwqCckYDQP45T+m/lHkHxRhGELY3TGsa6
WHG2QEOugWEU+3KAraxXxMa3TszpbY9ke+cgjgK5c9rN/v3ezufvqFMVEocWNBKW
QLpt6XbCol3xurpG/Dp7L6TTJdVqH67MyY9b/T5/DIB67LqI1ORnWtf37UjB5Jvl
gPr3oLkL5WBEqEmNS1Td+QdejsmBZkATeqi2iUjM3NVgLicZODv0NU0GiTB1alLB
bff4x/7lTlqJQ1zwh3LLAKlD/Br4Yda5nqxlnrrXL3WhJ36a79a++y6CBT6BvODp
kwI92JPeSuQ9tSasmya6ske8e1NV4pHxULGO3u/BABgXHUksPmbM/QIDAQABo4GS
MIGPMBoGA1UdEQQTMBGCCWxvY2FsaG9zdIcEfwAAATAMBgNVHRMBAf8EAjAAMA4G
A1UdDwEB/wQEAwIFoDATBgNVHSUEDDAKBggrBgEFBQcDATAdBgNVHQ4EFgQUNX5i
DrcC8W5cWssWurtSmqQDOR4wHwYDVR0jBBgwFoAUU05uGwD29J2y8btwhAnqWae1
WmwwDQYJKoZIhvcNAQELBQADggEBAFO805CvQw3lrALF96CkJt25CtbZHQjvQNPI
m5KvSshgTi6C/YF23kWF4dUHj+PcMZq6DIN6KBnmc9+I58am6IgcEGPU613FVz1e
634YUfwRjJZD9wTHqVTTPfYDGaZyasHdpahrzKog9EV1WB+ZD8wKMKp8D/+CZhi4
6m8Rxe8wmYy7HlblTDoA7uIj4zKCgkkU62F0fffYcDH3JeEgJoNlhzwoq2mp0/hc
GmQe0ya8YXzts+3yD3GQUMtc2riINg4BSlBuYBk/mOQjT9q14j0qDzKOC+7hiNFh
/CxpD82M3Oi+3VuF8gA0o+U+kvhrp7BZdx7Xw++WT7FD3scEESk=
-----END CERTIFICATE-----";

const RECEIVER_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----
MIIEvwIBADANBgkqhkiG9w0BAQEFAASCBKkwggSlAgEAAoIBAQDCoJyRgNA/jlP6
b+UeQfFGEYQtjdMaxrpYcbZAQ66BYRT7coCtrFfExrdOzOltj2R75yCOArlz2s3+
/d7O5++oUxUShxY0EpZAum3pdsKiXfG6ukb8OnsvpNMl1WofrszJj1v9Pn8MgHrs
uojU5Gda1/ftSMHkm+WA+veguQvlYESoSY1LVN35B16OyYFmQBN6qLaJSMzc1WAu
Jxk4O/Q1TQaJMHVqUsFt9/jH/uVOWolDXPCHcssAqUP8Gvhh1rmerGWeutcvdaEn
fprv1r77LoIFPoG84OmTAj3Yk95K5D21JqybJrqyR7x7U1XikfFQsY7e78EAGBcd
SSw+Zsz9AgMBAAECggEAA5pP26er8zPncmWGMxWwaYYjJr652i80kt+Oqp42Huyq
TpnzhNjXCmxNR2GmroxZequwIBYv0v5evX97PjmakkibcBYyadta5FmEda5o8vLU
lIrPNpW/OFtk5ziN+DEsVveBkey0EwoBJzGwHRTEpFtcGmHe6PmeeXvr1Tynr41y
OJOGvnblyITMZQ9e/dCRuRAvOqOg91U/CeBCt6oCQVuAF27NtR0CyNFL5d6K96to
bkoZZDE8OcfzP1ryqMvHnykF1bDk0hEC2Fm9K2PXVJwlM+i1Kp4OoUJGAGBzBEpC
5tt5jj3gwNwC2KdsiE+GZ18Tilq/7YXfp6IS4q16NwKBgQDmdSdN8aNiWbaMSr9N
8q8cHGbVOhtp0PwZ9MpCWIIjV8lHrA7kyGqtVsnJVsMf2e/jnOu62dM9fOCP2zFT
75TPrh61mStOcHPayOdGwpbm2r06VKRYnurhse8mt8e4NrdLJl0+785cSvVz/941
Yj7vKK8brMljKTqF7jW/cbAiPwKBgQDYMtXcmIv5lSJqZ4pQLlbtqyhkCXdBkqT4
DSBc6+HJHvtVTG4Zh8O8D9kZfyNT4dsQNTCHmOGwZk9TvAE89fsQdo34UhOqBmbW
A5bnDaEuuYqJRRJ+ysXU0QW9w/W95BM7r4VJtyQbkPoRwjJw64JfM7Cp+DwKtgYU
iooDYNeJwwKBgQCv9a1v9trQAj2+emf85RpMtWbS0Y4Syk1iqCQyag/bWnDFt5qb
lmbVONnTT9qmHCnsuWjHfv+qCAoR7MOKGfieZYzvDSciufvLhfAIeBTt6P/oZK4j
OBuQ/eHixxnIDob+6yjxH/qJP3aP/kI0snHo+0BQOip9+wHDNvF03iIk0wKBgQDS
e0tyZKGB7wt+hCdIQJUo9gVwvzZ3hIlPZZgoXw2GfL88IBjgiiipotQ92mVOeQiJ
Ev+YQ+MVlcWNQ/AApYo0UPeO1nmGgo0DtqLnd4GAt+qEEdcb0dYghw8L3QgWQ0Hm
Tc96IO7qV47eUy5AeUiH3w8TqzTpSKVKwkXzXAj7eQKBgQCpu7W9WKIinwpt87UV
jHvLFO6A3YWnn0FzVawOwGaChKyoPyngzGt5vznsIfu3hX79ppguGaRzF1vUv9Mb
sH7kFT+svLLeH14G5E8BMjuh19/xPYdLtepMTzRuHy03BG3SYj1yxVhiGBtRdqnD
CRrJtL+HKV012urtBGSaa7QxFw==
-----END PRIVATE KEY-----";

#[derive(Clone)]
struct CapturedRequest {
    method: Method,
    path: String,
    headers: HeaderMap,
    body: Bytes,
}

#[derive(Clone)]
struct ReceiverState {
    requests: Arc<Mutex<Vec<CapturedRequest>>>,
    attempts: Arc<AtomicUsize>,
}

async fn receiver_handler(
    State(state): State<ReceiverState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    state.requests.lock().unwrap().push(CapturedRequest {
        method,
        path: uri.path().to_owned(),
        headers,
        body,
    });
    if state.attempts.fetch_add(1, Ordering::SeqCst) == 0 {
        let mut response = StatusCode::SERVICE_UNAVAILABLE.into_response();
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("7"));
        response
    } else {
        StatusCode::OK.into_response()
    }
}

async fn spawn_https_receiver() -> (String, ReceiverState) {
    let state = ReceiverState {
        requests: Arc::new(Mutex::new(Vec::new())),
        attempts: Arc::new(AtomicUsize::new(0)),
    };
    let app = Router::new()
        .route("/hook", post(receiver_handler))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let cert = CertificateDer::from_pem_slice(RECEIVER_CERT_PEM.as_bytes()).unwrap();
    let key = PrivateKeyDer::from_pem_slice(RECEIVER_KEY_PEM.as_bytes()).unwrap();
    let config = ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![cert], key)
    .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let app = app.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(stream).await else {
                    return;
                };
                let service = TowerToHyperService::new(app.into_service::<hyper::body::Incoming>());
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(tls), service)
                    .await;
            });
        }
    });
    (format!("https://127.0.0.1:{}", address.port()), state)
}

struct LocalHttpsTransport {
    client: reqwest::Client,
    origin: String,
}

#[async_trait]
impl WebhookTransport for LocalHttpsTransport {
    async fn post_json(
        &self,
        url: &str,
        body: &[u8],
        headers: &[(&str, String)],
    ) -> Result<WebhookResponse, String> {
        let parsed = reqwest::Url::parse(url).map_err(|error| error.to_string())?;
        if parsed.scheme() != "https" || !url.starts_with(&self.origin) {
            return Err(format!("test transport rejected destination {url}"));
        }
        let mut request = self
            .client
            .post(parsed)
            .header(header::CONTENT_TYPE, "application/json");
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        let response = request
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
        let body = response
            .bytes()
            .await
            .map_err(|error| error.to_string())?
            .to_vec();
        Ok(WebhookResponse {
            status,
            body,
            retry_after,
        })
    }
}

fn verify_signature(header_value: &str, secret: &str, body: &[u8]) {
    let mut timestamp = None;
    let mut signatures = Vec::new();
    for part in header_value.split(',') {
        if let Some(value) = part.strip_prefix("t=") {
            timestamp = Some(value);
        } else if let Some(value) = part.strip_prefix("v1=") {
            signatures.push(value);
        }
    }
    let timestamp = timestamp.expect("signature includes timestamp");
    let timestamp_secs: u64 = timestamp.parse().expect("timestamp is numeric");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert!(now.abs_diff(timestamp_secs) <= 60);
    let mut signed = format!("{timestamp}.").into_bytes();
    signed.extend_from_slice(body);
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(&signed);
    let expected: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert!(
        signatures.contains(&expected.as_str()),
        "signature did not match {expected}"
    );
}

async fn drain_until_requests(
    store: &Store,
    transport: &dyn WebhookTransport,
    receiver: &ReceiverState,
    expected: usize,
) {
    for _ in 0..8 {
        if receiver.requests.lock().unwrap().len() >= expected {
            return;
        }
        process_once_with_transport(store, transport).await;
    }
    panic!(
        "receiver saw {} requests, expected at least {expected}",
        receiver.requests.lock().unwrap().len()
    );
}

#[tokio::test]
async fn endpoints_require_public_https_and_events_fan_out_to_active_destinations() {
    let _guard = TEST_LOCK.lock().await;
    let (store, secret, owner, base) = setup().await;
    let client = reqwest::Client::new();
    let public_doc: Value = client
        .get(format!("{base}/openapi/public.json"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(public_doc["paths"]["/v1/jobs"]["post"].is_object());
    assert!(public_doc["paths"].get("/v1/admin/tenants").is_none());
    let admin_doc = client
        .get(format!("{base}/openapi/admin.json"))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap();
    assert_eq!(admin_doc.status(), 403);

    let invalid = client
        .post(format!("{base}/v1/webhook-endpoints"))
        .bearer_auth(&secret)
        .json(&json!({"url": "http://example.com/hook", "event_types": ["transcript.ready"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), 400);
    let private = client
        .post(format!("{base}/v1/webhook-endpoints"))
        .bearer_auth(&secret)
        .json(&json!({"url": "https://127.0.0.1/hook", "event_types": ["transcript.ready"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(private.status(), 400);

    let create_body = json!({
        "url": "https://example.com/hook",
        "event_types": ["job.created", "transcript.ready"]
    });
    let first_create = client
        .post(format!("{base}/v1/webhook-endpoints"))
        .bearer_auth(&secret)
        .header("idempotency-key", "hook-create")
        .json(&create_body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let created: Value = first_create.json().await.unwrap();
    let replay: Value = client
        .post(format!("{base}/v1/webhook-endpoints"))
        .bearer_auth(&secret)
        .header("idempotency-key", "hook-create")
        .json(&create_body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay, created);
    let endpoint_id = created["id"].as_str().unwrap();
    let first_secret = created["secret"].as_str().unwrap();
    assert_eq!(created["status"], "pending");
    assert!(first_secret.starts_with("sapwhsec_"));
    let stored_secret: String =
        sqlx::query_scalar("SELECT secret FROM webhook_secrets WHERE endpoint_id = $1")
            .bind(uuid::Uuid::parse_str(endpoint_id).unwrap())
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert!(stored_secret.starts_with("v1:"));
    assert_ne!(stored_secret, first_secret);

    let listed: Value = client
        .get(format!("{base}/v1/webhook-endpoints"))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(listed[0].get("secret").is_none());

    let verify: Value = client
        .post(format!("{base}/v1/webhook-endpoints/{endpoint_id}/verify"))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        verify["dns_challenge"]["name"],
        "_sap-verification.example.com."
    );
    assert!(
        verify["dns_challenge"]["value"]
            .as_str()
            .unwrap()
            .starts_with("sap-verify-")
    );

    let rotated: Value = client
        .post(format!(
            "{base}/v1/webhook-endpoints/{endpoint_id}/rotate-secret"
        ))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(rotated["secret"], first_secret);
    let (_, secrets) = store
        .webhook_endpoint_target(uuid::Uuid::parse_str(endpoint_id).unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(secrets.len(), 2);

    sqlx::query("UPDATE webhook_endpoints SET status = 'active' WHERE id = $1")
        .bind(uuid::Uuid::parse_str(endpoint_id).unwrap())
        .execute(store.pool())
        .await
        .unwrap();

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let audio_id = create_job_input(&store, owner, &suffix).await;
    let job = client
        .post(format!("{base}/v1/jobs"))
        .bearer_auth(&secret)
        .json(&json!({"audio_id": audio_id}))
        .send()
        .await
        .unwrap();
    assert_eq!(job.status(), 200);
    let deliveries: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM webhook_deliveries d \
         JOIN webhook_events e ON e.id = d.event_id \
         WHERE e.app_id = $1 AND e.event_type = 'job.created'",
    )
    .bind(owner.app_id.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(deliveries, 1);

    let deleted = client
        .delete(format!("{base}/v1/webhook-endpoints/{endpoint_id}"))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), 204);
}

#[tokio::test]
async fn worker_delivers_signed_retries_and_updates_delivery_state() {
    let _guard = TEST_LOCK.lock().await;
    let (store, secret, owner, base) = setup().await;
    let (receiver_url, receiver) = spawn_https_receiver().await;
    let endpoint_id = uuid::Uuid::new_v4();
    let webhook_secret = format!("sapwhsec_{}", uuid::Uuid::new_v4().simple());
    let endpoint_url = format!("{receiver_url}/hook");
    store
        .create_webhook_endpoint(
            owner,
            endpoint_id,
            &endpoint_url,
            &["job.created".to_owned()],
            &webhook_secret,
        )
        .await
        .unwrap();
    sqlx::query("UPDATE webhook_endpoints SET status = 'active' WHERE id = $1")
        .bind(endpoint_id)
        .execute(store.pool())
        .await
        .unwrap();

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let audio_id = create_job_input(&store, owner, &suffix).await;
    let job = reqwest::Client::new()
        .post(format!("{base}/v1/jobs"))
        .bearer_auth(&secret)
        .json(&json!({"audio_id": audio_id}))
        .send()
        .await
        .unwrap();
    assert_eq!(job.status(), 200);

    let delivery = sqlx::query(
        "SELECT id, event_id FROM webhook_deliveries \
         WHERE endpoint_id = $1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(endpoint_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    let delivery_id: uuid::Uuid = delivery.get("id");
    let event_id: uuid::Uuid = delivery.get("event_id");

    let certificate = reqwest::Certificate::from_pem(RECEIVER_CA_PEM.as_bytes()).unwrap();
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .add_root_certificate(certificate)
        .build()
        .unwrap();
    let transport = LocalHttpsTransport {
        client,
        origin: receiver_url,
    };

    drain_until_requests(&store, &transport, &receiver, 1).await;
    let failed = sqlx::query(
        "SELECT status, attempts, last_status, last_error, \
                next_attempt_at > now() + interval '5 seconds' AS delayed \
         FROM webhook_deliveries WHERE id = $1",
    )
    .bind(delivery_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(failed.get::<String, _>("status"), "pending");
    assert_eq!(failed.get::<i32, _>("attempts"), 1);
    assert_eq!(failed.get::<Option<i32>, _>("last_status"), Some(503));
    assert_eq!(
        failed.get::<Option<String>, _>("last_error").as_deref(),
        Some("receiver returned HTTP 503")
    );
    assert!(failed.get::<bool, _>("delayed"));

    sqlx::query("UPDATE webhook_deliveries SET next_attempt_at = now() WHERE id = $1")
        .bind(delivery_id)
        .execute(store.pool())
        .await
        .unwrap();
    drain_until_requests(&store, &transport, &receiver, 2).await;

    let succeeded = sqlx::query(
        "SELECT status, attempts, last_status, last_error, \
                delivered_at IS NOT NULL AS delivered \
         FROM webhook_deliveries WHERE id = $1",
    )
    .bind(delivery_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(succeeded.get::<String, _>("status"), "succeeded");
    assert_eq!(succeeded.get::<i32, _>("attempts"), 2);
    assert_eq!(succeeded.get::<Option<i32>, _>("last_status"), Some(200));
    assert_eq!(succeeded.get::<Option<String>, _>("last_error"), None);
    assert!(succeeded.get::<bool, _>("delivered"));

    let requests = receiver.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].body, requests[1].body);
    for request in &requests {
        assert_eq!(request.method, Method::POST);
        assert_eq!(request.path, "/hook");
        assert_eq!(
            request.headers.get(header::CONTENT_TYPE).unwrap(),
            "application/json"
        );
        assert_eq!(
            request.headers.get("sap-event-id").unwrap(),
            event_id.to_string().as_str()
        );
        assert_eq!(
            request.headers.get("sap-event-type").unwrap(),
            "job.created"
        );
        assert_eq!(
            request.headers.get("sap-delivery-id").unwrap(),
            delivery_id.to_string().as_str()
        );
        let signature = request
            .headers
            .get("sap-signature")
            .unwrap()
            .to_str()
            .unwrap();
        verify_signature(signature, &webhook_secret, &request.body);

        let event: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(event["id"], json!(event_id));
        assert_eq!(event["type"], "job.created");
        assert!(
            event["createdAt"]
                .as_str()
                .is_some_and(|value| !value.is_empty())
        );
        assert_eq!(event["data"]["audio_id"], json!(audio_id));
        assert!(event["data"]["job_id"].as_str().is_some());
    }
}

#[tokio::test]
async fn session_assembly_and_retranscription_jobs_emit_job_created_events() {
    let _guard = TEST_LOCK.lock().await;
    let (store, _secret, owner, _base) = setup().await;
    let session = store
        .create_session(owner, "local", DraftMode::Server, "audio/wav", json!({}))
        .await
        .unwrap();
    store
        .add_session_chunk(owner, session, 0, 0, 0, "chunk-old", 1)
        .await
        .unwrap();
    let assembly_job = store.close_session(owner, session).await.unwrap()[0];
    let assembly_event: Option<Value> = sqlx::query_scalar(
        "SELECT data FROM webhook_events \
         WHERE tenant_id = $1 AND app_id = $2 AND event_type = 'job.created' \
           AND data->>'job_id' = $3",
    )
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .bind(assembly_job.0.to_string())
    .fetch_optional(store.pool())
    .await
    .unwrap();
    let assembly_event = assembly_event.expect("assembly job.created event");
    assert!(assembly_event["audio_id"].is_null());

    let assembled = AudioObjectId::new();
    store
        .create_audio(
            owner,
            &AudioObject {
                id: assembled,
                destination: "local".into(),
                object_key: format!("assembled-{}", uuid::Uuid::new_v4()),
                media_type: "audio/wav".into(),
                size_bytes: 1,
            },
        )
        .await
        .unwrap();
    sqlx::query("UPDATE jobs SET audio_id = $1, status = 'succeeded' WHERE id = $2")
        .bind(assembled.0)
        .bind(assembly_job.0)
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE work_items SET status = 'succeeded' WHERE job_id = $1")
        .bind(assembly_job.0)
        .execute(store.pool())
        .await
        .unwrap();
    let transcription_jobs = store
        .create_session_transcription_jobs(owner, session, &json!({}))
        .await
        .unwrap();
    assert_eq!(transcription_jobs.len(), 1);
    let transcription_event: Option<Value> = sqlx::query_scalar(
        "SELECT data FROM webhook_events \
         WHERE tenant_id = $1 AND app_id = $2 AND event_type = 'job.created' \
           AND data->>'job_id' = $3",
    )
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .bind(transcription_jobs[0].0.to_string())
    .fetch_optional(store.pool())
    .await
    .unwrap();
    let transcription_event = transcription_event.expect("transcription job.created event");
    assert_eq!(
        transcription_event["audio_id"],
        json!(assembled.0.to_string())
    );
}

#[tokio::test]
async fn canceled_job_events_are_not_advertised() {
    let _guard = TEST_LOCK.lock().await;
    let (_store, secret, _owner, _base) = setup().await;
    let response = reqwest::Client::new()
        .post(format!("{_base}/v1/webhook-endpoints"))
        .bearer_auth(&secret)
        .json(&json!({
            "url": "https://example.com/canceled",
            "event_types": ["job.canceled"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
}

#[tokio::test]
async fn webhook_retry_window_is_time_based_and_retry_after_is_clamped() {
    let _guard = TEST_LOCK.lock().await;
    let (store, _secret, owner, _base) = setup().await;
    let endpoint_id = uuid::Uuid::new_v4();
    let webhook_secret = format!("sapwhsec_{}", uuid::Uuid::new_v4().simple());
    store
        .create_webhook_endpoint(
            owner,
            endpoint_id,
            "https://example.com/window",
            &["job.created".to_owned()],
            &webhook_secret,
        )
        .await
        .unwrap();
    let event_id = uuid::Uuid::new_v4();
    sqlx::query(
        "INSERT INTO webhook_events (id, tenant_id, app_id, event_type, data) \
         VALUES ($1, $2, $3, 'job.created', '{}'::jsonb)",
    )
    .bind(event_id)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .execute(store.pool())
    .await
    .unwrap();
    let delivery_id = uuid::Uuid::new_v4();
    sqlx::query(
        "INSERT INTO webhook_deliveries (id, event_id, endpoint_id, attempts) \
         VALUES ($1, $2, $3, 12)",
    )
    .bind(delivery_id)
    .bind(event_id)
    .bind(endpoint_id)
    .execute(store.pool())
    .await
    .unwrap();
    store
        .fail_webhook_delivery(
            delivery_id,
            Some(503),
            "receiver unavailable",
            Some(Duration::from_secs(10 * 24 * 60 * 60)),
        )
        .await
        .unwrap();
    let row = sqlx::query(
        "SELECT status, next_attempt_at <= now() + interval '72 hours' AS within_window, \
                next_attempt_at > now() + interval '71 hours' AS clamped \
         FROM webhook_deliveries WHERE id = $1",
    )
    .bind(delivery_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("status"), "pending");
    assert!(row.get::<bool, _>("within_window"));
    assert!(row.get::<bool, _>("clamped"));

    sqlx::query(
        "UPDATE webhook_deliveries SET created_at = now() - interval '73 hours' WHERE id = $1",
    )
    .bind(delivery_id)
    .execute(store.pool())
    .await
    .unwrap();
    store
        .fail_webhook_delivery(delivery_id, Some(503), "receiver unavailable", None)
        .await
        .unwrap();
    let status: String = sqlx::query_scalar("SELECT status FROM webhook_deliveries WHERE id = $1")
        .bind(delivery_id)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(status, "failed");
}

#[tokio::test]
async fn webhook_history_prune_keeps_recent_and_pending_deliveries() {
    let _guard = TEST_LOCK.lock().await;
    let (store, _secret, owner, _base) = setup().await;
    let endpoint_id = uuid::Uuid::new_v4();
    let webhook_secret = format!("sapwhsec_{}", uuid::Uuid::new_v4().simple());
    store
        .create_webhook_endpoint(
            owner,
            endpoint_id,
            "https://example.com/prune",
            &["job.created".to_owned()],
            &webhook_secret,
        )
        .await
        .unwrap();
    let old_event = uuid::Uuid::new_v4();
    let old_pending_event = uuid::Uuid::new_v4();
    let recent_event = uuid::Uuid::new_v4();
    for (id, old) in [
        (old_event, true),
        (old_pending_event, true),
        (recent_event, false),
    ] {
        sqlx::query(
            "INSERT INTO webhook_events (id, tenant_id, app_id, event_type, data, created_at) \
             VALUES ($1, $2, $3, 'job.created', '{}'::jsonb, \
                     now() - CASE WHEN $4 THEN interval '2 days' ELSE interval '0 seconds' END)",
        )
        .bind(id)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .bind(old)
        .execute(store.pool())
        .await
        .unwrap();
    }
    let old_delivery = uuid::Uuid::new_v4();
    let old_pending_delivery = uuid::Uuid::new_v4();
    let recent_delivery = uuid::Uuid::new_v4();
    sqlx::query(
        "INSERT INTO webhook_deliveries (id, event_id, endpoint_id, status, created_at) VALUES \
         ($1, $2, $3, 'succeeded', now() - interval '2 days'), \
         ($4, $5, $3, 'pending', now() - interval '2 days'), \
         ($6, $7, $3, 'succeeded', now())",
    )
    .bind(old_delivery)
    .bind(old_event)
    .bind(endpoint_id)
    .bind(old_pending_delivery)
    .bind(old_pending_event)
    .bind(recent_delivery)
    .bind(recent_event)
    .execute(store.pool())
    .await
    .unwrap();
    let removed = store
        .prune_webhook_history(Duration::from_secs(24 * 60 * 60))
        .await
        .unwrap();
    assert!(removed >= 2);
    let events: Vec<uuid::Uuid> =
        sqlx::query_scalar("SELECT id FROM webhook_events WHERE app_id = $1")
            .bind(owner.app_id.0)
            .fetch_all(store.pool())
            .await
            .unwrap();
    assert!(events.contains(&old_pending_event));
    assert!(events.contains(&recent_event));
    assert!(!events.contains(&old_event));
    let deliveries: Vec<uuid::Uuid> =
        sqlx::query_scalar("SELECT id FROM webhook_deliveries WHERE endpoint_id = $1")
            .bind(endpoint_id)
            .fetch_all(store.pool())
            .await
            .unwrap();
    assert!(deliveries.contains(&old_pending_delivery));
    assert!(deliveries.contains(&recent_delivery));
    assert!(!deliveries.contains(&old_delivery));
}
