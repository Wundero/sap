use std::collections::HashMap;
use std::sync::Arc;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{ApiKeyId, AppId, TenantId};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, all_scopes, generate_api_key, hash_credential};
use sap_store::{QuotaRequest, Store};
use serde_json::Value;
use uuid::Uuid;

#[tokio::test]
async fn quotas_reserve_atomically_and_request_rate_limit_is_durable() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424247)")
        .execute(&mut *db_lock)
        .await
        .unwrap();

    let suffix = Uuid::new_v4().simple().to_string();
    let tenant = TenantId::new();
    store
        .create_tenant(tenant, &format!("quota-tenant-{suffix}"))
        .await
        .unwrap();
    let app = AppId::new();
    let principal = store
        .create_app(app, tenant, &format!("quota-app-{suffix}"))
        .await
        .unwrap();
    store.allow_destination(app, "local").await.unwrap();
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

    let owner = sap_domain::ResourceOwner {
        tenant_id: tenant,
        app_id: app,
    };
    store
        .set_quota_policy(tenant, "tenant", &tenant.to_string(), "concurrent_jobs", 1)
        .await
        .unwrap();
    let first = Uuid::new_v4();
    store
        .reserve_quota(
            first,
            owner,
            None,
            &[QuotaRequest {
                dimension: "concurrent_jobs".into(),
                amount: 1,
            }],
            60,
        )
        .await
        .unwrap();
    let second = Uuid::new_v4();
    assert!(matches!(
        store
            .reserve_quota(
                second,
                owner,
                None,
                &[QuotaRequest {
                    dimension: "concurrent_jobs".into(),
                    amount: 1,
                }],
                60,
            )
            .await,
        Err(sap_store::StoreError::QuotaExceeded { .. })
    ));
    store.release_quota(first).await.unwrap();
    store
        .reserve_quota(
            second,
            owner,
            None,
            &[QuotaRequest {
                dimension: "concurrent_jobs".into(),
                amount: 1,
            }],
            60,
        )
        .await
        .unwrap();
    store.release_quota(second).await.unwrap();

    store
        .set_quota_policy(
            tenant,
            "tenant",
            &tenant.to_string(),
            "uploaded_bytes_month",
            5,
        )
        .await
        .unwrap();

    store
        .set_quota_policy(tenant, "tenant", &tenant.to_string(), "stored_bytes", 5)
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("sap-quota-test-{suffix}"));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let app_server = api::router(api::AppState {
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
    let server = tokio::spawn(async move { axum::serve(listener, app_server).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{address}");

    let denied = client
        .post(format!("{base}/v1/audio"))
        .bearer_auth(&secret)
        .body(vec![0_u8; 6])
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 429);
    let body: Value = denied.json().await.unwrap();
    assert_eq!(body["error"], "quota_exceeded");
    assert_eq!(body["dimension"], "uploaded_bytes_month");

    let accepted = client
        .post(format!("{base}/v1/audio"))
        .bearer_auth(&secret)
        .body(vec![0_u8; 5])
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status(), 200);

    store
        .set_quota_policy(tenant, "app", &app.to_string(), "requests_per_minute", 2)
        .await
        .unwrap();
    for _ in 0..2 {
        let response = client
            .get(format!("{base}/v1/recordings"))
            .bearer_auth(&secret)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
    }
    let limited = client
        .get(format!("{base}/v1/recordings"))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap();
    assert_eq!(limited.status(), 429);
    let body: Value = limited.json().await.unwrap();
    assert_eq!(body["error"], "rate_limited");

    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}
