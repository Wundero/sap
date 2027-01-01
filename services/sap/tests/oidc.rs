use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jsonwebtoken::{Algorithm, EncodingKey, Header};
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{AppId, TenantId};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, OidcConfig, all_scopes};
use sap_store::Store;
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const MODULUS: &str = "uyaJ1X1sXjdgtzm-sDyzOZXb2K0gvTnMQwicXlFV_fT6AGEGKew7W0StZFCTInLBgOQB8MevN16rtV2YIZRb2V7QSl6MOzVnGAzL6WNe6KiDSjZ67NkTYyy4kCkinRzniIX8zDjn9GgXXSvCx54E3pRRphRk5eGsm0CdCl35-iSZEsIaTrBd0lGnCyiun-cBEzaliSLymXRDlaqqH3SSuM1uRxr8XRsDWXPZ9RuI6Jvb88jH2w30nAnC5C-A_lwJ8e8dbMJ0H2rLudrMuLCGZ7GFw4gsu7riCU6wksa9XpW7Z5-JDZqHv50HiCH_FWw68znUt9B5HSZFdI6MLgJ67Q";

fn token(issuer: &str, audience: &str, subject: &str) -> String {
    let exp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 300;
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("test-key".into());
    jsonwebtoken::encode(
        &header,
        &json!({"iss": issuer, "aud": audience, "sub": subject, "exp": exp}),
        &EncodingKey::from_rsa_pem(include_bytes!("fixtures/oidc-test-key.pem")).unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn oidc_tokens_validate_jwks_and_map_to_existing_principals() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424245)")
        .execute(&mut *db_lock)
        .await
        .unwrap();

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let issuer = format!("https://issuer-{suffix}.example");
    let audience = "sap".to_owned();
    let tenant = TenantId::new();
    store
        .create_tenant(tenant, &format!("oidc-tenant-{suffix}"))
        .await
        .unwrap();
    let app = AppId::new();
    let principal = store
        .create_app(app, tenant, &format!("oidc-app-{suffix}"))
        .await
        .unwrap();
    let scopes: Vec<String> = all_scopes().into_iter().collect();
    store
        .create_oidc_identity(&issuer, "subject-1", principal, "member", &scopes)
        .await
        .unwrap();

    let jwks = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/jwks"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "keys": [{
                "kty": "RSA",
                "kid": "test-key",
                "use": "sig",
                "alg": "RS256",
                "n": MODULUS,
                "e": "AQAB"
            }]
        })))
        .mount(&jwks)
        .await;

    let root = std::env::temp_dir().join(format!("sap-oidc-test-{suffix}"));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let auth = AuthService::new(store.clone(), AuthMode::Required).with_oidc(OidcConfig {
        issuer: issuer.clone(),
        audience: audience.clone(),
        jwks_uri: format!("{}/jwks", jwks.uri()),
        cache_ttl: Duration::from_secs(300),
    });
    let app = api::router(api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        cluster: None,
        shutdown: Default::default(),
        store: store.clone(),
        auth,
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
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    let endpoint = format!("http://{address}/v1/recordings");

    let valid = client
        .get(&endpoint)
        .bearer_auth(token(&issuer, &audience, "subject-1"))
        .send()
        .await
        .unwrap();
    assert_eq!(valid.status(), 200);

    let wrong_audience = client
        .get(&endpoint)
        .bearer_auth(token(&issuer, "other-audience", "subject-1"))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_audience.status(), 401);

    let wrong_issuer = client
        .get(&endpoint)
        .bearer_auth(token("https://other.example", &audience, "subject-1"))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_issuer.status(), 401);

    let unknown_subject = client
        .get(&endpoint)
        .bearer_auth(token(&issuer, &audience, "unknown"))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown_subject.status(), 401);

    store
        .disable_oidc_identity(&issuer, "subject-1")
        .await
        .unwrap();
    let disabled = client
        .get(&endpoint)
        .bearer_auth(token(&issuer, &audience, "subject-1"))
        .send()
        .await
        .unwrap();
    assert_eq!(disabled.status(), 401);

    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}
