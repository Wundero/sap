use std::collections::HashMap;
use std::sync::Arc;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{ApiKeyId, AppId, TenantId};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, all_scopes, generate_api_key, hash_credential};
use sap_store::Store;
use serde_json::json;

#[tokio::test]
async fn failed_auth_is_limited_per_source_across_rotating_credentials_and_tickets() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    sqlx::query("DELETE FROM auth_failure_counters")
        .execute(store.pool())
        .await
        .unwrap();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tenant = TenantId::new();
    store
        .create_tenant(tenant, &format!("throttle-tenant-{suffix}"))
        .await
        .unwrap();
    let app = AppId::new();
    let principal = store
        .create_app(app, tenant, &format!("throttle-app-{suffix}"))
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
    let root = std::env::temp_dir().join(format!("sap-throttle-test-{suffix}"));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let state = api::AppState {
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
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server =
        tokio::spawn(async move { axum::serve(listener, api::router(state)).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{address}");

    for attempt in 0..20 {
        let response = client
            .get(format!("{base}/v1/recordings"))
            .bearer_auth(format!("sapk_rotating_{attempt}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 401);
    }
    let limited = client
        .get(format!("{base}/v1/recordings"))
        .bearer_auth("sapk_a_fresh_guess")
        .send()
        .await
        .unwrap();
    assert_eq!(limited.status(), 429);
    let body: serde_json::Value = limited.json().await.unwrap();
    assert_eq!(body["error"], "rate_limited");

    sqlx::query("DELETE FROM auth_failure_counters")
        .execute(store.pool())
        .await
        .unwrap();
    let recording_id = uuid::Uuid::new_v4();
    for attempt in 0..20 {
        let response = client
            .get(format!(
                "{base}/v1/recordings/{recording_id}/stream?ticket=sapt_rotating_{attempt}"
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 401);
    }
    let limited = client
        .get(format!(
            "{base}/v1/recordings/{recording_id}/stream?ticket=sapt_fresh_guess"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(limited.status(), 429);

    let _: serde_json::Value = json!({});
    sqlx::query("DELETE FROM auth_failure_counters")
        .execute(store.pool())
        .await
        .unwrap();
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}
