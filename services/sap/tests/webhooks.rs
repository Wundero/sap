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
use hmac::{Hmac, Mac};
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

async fn setup() -> (Store, String, ResourceOwner, String) {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_sdk_test".into());
    let store = Store::connect_with_webhook_key(&url, Some([7; 32]))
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
        store: store.clone(),
        auth: AuthService::new(store.clone(), AuthMode::Required),
        audio_stores: AudioStoreRegistry::new("local", stores).unwrap(),
        embedder: None,
        live_transcriber: None,
        tts: None,
        agent: None,
        acoustic_wake: None,
        models: None,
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

const RECEIVER_CERT_PEM: &str = "-----BEGIN CERTIFICATE-----
MIIDTjCCAjagAwIBAgIUZGAqKpyyDelR9n1Y/Y7fNAPc0FswDQYJKoZIhvcNAQEL
BQAwFDESMBAGA1UEAwwJbG9jYWxob3N0MCAXDTI2MTIyNDAzMjczN1oYDzIxMjYx
MTMwMDMyNzM3WjAUMRIwEAYDVQQDDAlsb2NhbGhvc3QwggEiMA0GCSqGSIb3DQEB
AQUAA4IBDwAwggEKAoIBAQCvxXX2hH15wZ/t2MM6Z6gg0G2BufHbv/qpu765elQk
emlLv7llJS43E5rL3gnlsxqhGK1okXTEkwoMvqwqc3urszzvmhR9DKcoPOZGFXM2
LSiur9koC9tVg6/+2CuuvGJa3i/FQJZpKF4wEwp1Gwd/3ildsCirIJCRLultzbBX
p3yJCEHKEqF68/d/pQTSImQkpxFbLtAjmU5SCoZZDYCFsytNhlca8WzVRVDoZQV9
5ag6gYzTDqYux//3SGkjO4ThS/fzS58yIa64ptmT1MutPTO8B8y5O8Q3j9g8kE/l
mdxMRZqN0WPxJWL2WKcB3spy5NezYy5XP5N8RoTOVuqrAgMBAAGjgZUwgZIwHQYD
VR0OBBYEFO8/E/Vilk7L3QnBcyGIwEf9W8KKMB8GA1UdIwQYMBaAFO8/E/Vilk7L
3QnBcyGIwEf9W8KKMBoGA1UdEQQTMBGCCWxvY2FsaG9zdIcEfwAAATAPBgNVHRMB
Af8EBTADAQH/MA4GA1UdDwEB/wQEAwICpDATBgNVHSUEDDAKBggrBgEFBQcDATAN
BgkqhkiG9w0BAQsFAAOCAQEAVOEQPpWIIOkLFnhVnBn7d8hp2q/o52/ElExG4tCN
vPVAv8tngzCm+KipuRwnUuOmUXh+G2XA8n1VvtnjD/59R2JEYQHkULPr5V29VZSX
qjFzSJ/sfyQ5QEFmvAdQGcKLTg9zdU8FhLJxFNB1jFaJCjnIYBg9/rV9beBZOZRU
VBYnpBj2jDa1mULi1FAj4ejIKJXGm2labNLA8LhcGo76qvSjjuqJumlDX2LEXojX
Fv0QFDVZh+LEMpDy1H2jofVS3u2FoPe4/B3/6W7lnR5MCaySPt8zswC2RehYUcq4
xRR0Dd1nq5IVwphxi3E+4SxgTsJa9SC5UDZseKKIZglWGw==
-----END CERTIFICATE-----
";

const RECEIVER_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----
MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQCvxXX2hH15wZ/t
2MM6Z6gg0G2BufHbv/qpu765elQkemlLv7llJS43E5rL3gnlsxqhGK1okXTEkwoM
vqwqc3urszzvmhR9DKcoPOZGFXM2LSiur9koC9tVg6/+2CuuvGJa3i/FQJZpKF4w
Ewp1Gwd/3ildsCirIJCRLultzbBXp3yJCEHKEqF68/d/pQTSImQkpxFbLtAjmU5S
CoZZDYCFsytNhlca8WzVRVDoZQV95ag6gYzTDqYux//3SGkjO4ThS/fzS58yIa64
ptmT1MutPTO8B8y5O8Q3j9g8kE/lmdxMRZqN0WPxJWL2WKcB3spy5NezYy5XP5N8
RoTOVuqrAgMBAAECggEADOUEgvtnPq//E1jMKBQdcZxr9cQpXQ1xZ+0RA23yj3zq
p2O/FKkTAd4oHf3OmUSq/T4TnDc6t+0KVxlp0fEIFcMfz+GfnSjfeARq526AnDnZ
FGLShuCPzG8zt+At6P/pWApl7Y32bgWuTmjz/HFPx7tv929XHG688rNC7QsI48H5
2/GEi8r77iRTfS6pcqbP5YIbelXFanKqslthozKHrXl10lYPxGQoFqkpV4Zy+u70
K/7/7iEojOX6BI6kbIiZiZbcSJOxhj5eiN00+yjxAIzfj47H/nhvthss3MmwaGvu
yU5/ajWeIuZcT/J/GelqLKO7bQGCi7EBw1DaDVtAYQKBgQDouvHWwQbdDQHF8pFP
eg5TztwXGGjKwGB+payZoO+3PpJ/u0kxCv2KbjWW/K7CoPAS9rBGtKZiZ+GuNWws
XgnEmmBlc38csG59/jnUAOhL2pwX1O2olqZu7GwmvJeBRUOlQTw4IyOT4wS9yY26
4A+mQlP1p0Hq9DrdCXECqZ5m0QKBgQDBWJK2cr6d5LRqO1s9EGpmpEy9pHUe1qrQ
ykxPmYMGlgLAQ12Br8WOL7741SLDDOf/4Nq+v3PupJdhTxFQlwylGba569EKgJkc
eKtOtyrwQ7X8iemiyQKLGN6tMFllplBxUHdM+U3arU8blFi6CXrWIIL+JMlgarht
rMl8qJjQuwKBgFPWrLJZfRh6zA28MX65EJo+ZejoATAxF1HoawI5CMIxh2L+XAKP
3ABXbXTD+Ezi3zllpuEByQKgO5ufYSWmhsxNdLZ3Ye463MMEp15pKUXSLfMj4K2f
/7rr7pYR0F5gTlsk4gWzGuj2mkmoZydP+jNBp69SHpv+eYoREaYM5qRRAoGBAKo+
/riuYtAPMRmVeGpViQsmQvh91i84YKKGbxlsF+Z1sqhu6OgnyPHBcwwSSJCtTZ+O
864gUMninfUuNRXcW2MJOE+PqLrxr2BVlKo0ORfk11suaM5Q5u9qD7E6MI2EG7Mb
YmEh6H7UOiMTxejSLhpb+FwmMje24PyZt7UPk7e/AoGBAOcLcGdsOqN2H8tFPn/L
pvw6qQKaXcFjK0d8QQZ7csXlt5ONQi6GmiM0CmK1aSIDTS2aRHc4orU10OU/TUcM
+Uc1tOsTWhNs3Cv3+vcoGgzQw7Y/qmSkI9XuqXtmLaUkhsknLCD4Vr8dJwxyjwvV
7+F9fSCmgfRM+lVDyIHRMoRa
-----END PRIVATE KEY-----
";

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
    let config = ServerConfig::builder()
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

    let certificate = reqwest::Certificate::from_pem(RECEIVER_CERT_PEM.as_bytes()).unwrap();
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
