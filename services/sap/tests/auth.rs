use std::collections::HashMap;
use std::sync::Arc;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{ApiKeyId, AppId, TenantId};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, all_scopes, generate_api_key, hash_credential};
use sap_store::Store;
use serde_json::{Value, json};

async fn app_key(store: &Store, app_id: AppId, role: &str, scopes: &[String]) -> String {
    let principal = store.app_principal(app_id).await.unwrap().unwrap();
    let secret = generate_api_key("sapk_");
    store
        .create_api_key(
            ApiKeyId::new(),
            principal,
            &hash_credential(&secret),
            role,
            scopes,
            None,
        )
        .await
        .unwrap();
    secret
}

#[tokio::test]
async fn api_keys_enforce_scopes_roles_revocation_and_app_isolation() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424244)")
        .execute(&mut *db_lock)
        .await
        .unwrap();

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tenant = TenantId::new();
    store
        .create_tenant(tenant, &format!("tenant-{suffix}"))
        .await
        .unwrap();
    let app_a = AppId::new();
    store
        .create_app(app_a, tenant, &format!("app-a-{suffix}"))
        .await
        .unwrap();
    let app_b = AppId::new();
    store
        .create_app(app_b, tenant, &format!("app-b-{suffix}"))
        .await
        .unwrap();
    store.allow_destination(app_a, "local").await.unwrap();
    store.allow_destination(app_b, "local").await.unwrap();

    let writer_only = app_key(&store, app_a, "member", &["audio:write".to_owned()]).await;
    let full: Vec<String> = all_scopes().into_iter().collect();
    let full_key = app_key(&store, app_a, "member", &full).await;
    let reader_b = app_key(&store, app_b, "viewer", &[]).await;
    let revoked = app_key(&store, app_a, "member", &full).await;
    let revoked_hash = hash_credential(&revoked);
    let key_id: uuid::Uuid = sqlx::query_scalar(
        "SELECT k.id FROM api_keys k JOIN principals p ON p.id = k.principal_id \
         WHERE k.secret_hash = $1",
    )
    .bind(&revoked_hash)
    .fetch_one(store.pool())
    .await
    .unwrap();
    store.revoke_api_key(ApiKeyId(key_id)).await.unwrap();

    let root = std::env::temp_dir().join(format!("sap-auth-test-{suffix}"));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let app = api::router(api::AppState {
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
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{address}");

    let preflight = client
        .request(reqwest::Method::OPTIONS, format!("{base}/v1/recordings"))
        .header("Origin", "https://app.example")
        .header("Access-Control-Request-Method", "POST")
        .header(
            "Access-Control-Request-Headers",
            "authorization,content-type,idempotency-key",
        )
        .send()
        .await
        .unwrap();
    assert_eq!(preflight.status(), 200);
    assert_eq!(
        preflight.headers()["access-control-allow-origin"],
        "https://app.example"
    );
    assert_eq!(
        preflight.headers()["access-control-allow-credentials"],
        "true"
    );
    assert_eq!(
        preflight.headers()["access-control-allow-headers"],
        "authorization,content-type,idempotency-key"
    );

    let cors_get = client
        .get(format!("{base}/v1/recordings"))
        .header("Origin", "https://app.example")
        .header("Cookie", "session=test")
        .bearer_auth(&full_key)
        .send()
        .await
        .unwrap();
    assert_eq!(cors_get.status(), 200);
    assert_eq!(
        cors_get.headers()["access-control-allow-origin"],
        "https://app.example"
    );
    assert_eq!(
        cors_get.headers()["access-control-allow-credentials"],
        "true"
    );

    let no_auth = client
        .get(format!("{base}/v1/recordings"))
        .send()
        .await
        .unwrap();
    assert_eq!(no_auth.status(), 401);
    assert_eq!(no_auth.headers()["www-authenticate"], "Bearer");

    let invalid = client
        .get(format!("{base}/v1/recordings"))
        .bearer_auth("sapk_invalid")
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), 401);

    let no_read_scope = client
        .get(format!("{base}/v1/recordings"))
        .bearer_auth(&writer_only)
        .send()
        .await
        .unwrap();
    assert_eq!(no_read_scope.status(), 403);

    let created: Value = client
        .post(format!("{base}/v1/recordings"))
        .bearer_auth(&full_key)
        .json(&json!({"source": "live", "destination": "local"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let recording_id = created["id"].as_str().unwrap();

    let visible = client
        .get(format!("{base}/v1/recordings/{recording_id}"))
        .bearer_auth(&full_key)
        .send()
        .await
        .unwrap();
    assert_eq!(visible.status(), 200);

    let foreign = client
        .get(format!("{base}/v1/recordings/{recording_id}"))
        .bearer_auth(&reader_b)
        .send()
        .await
        .unwrap();
    assert_eq!(foreign.status(), 404);

    let unauthenticated_upgrade = client
        .get(format!(
            "{base}/v1/recordings/{recording_id}/stream?access_token={full_key}"
        ))
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        .send()
        .await
        .unwrap();
    assert_eq!(unauthenticated_upgrade.status(), 401);

    let revoked_response = client
        .get(format!("{base}/v1/recordings"))
        .bearer_auth(&revoked)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked_response.status(), 401);

    let admin_with_app_key = client
        .post(format!("{base}/v1/admin/tenants"))
        .bearer_auth(&full_key)
        .json(&json!({"name": format!("forbidden-{suffix}")}))
        .send()
        .await
        .unwrap();
    assert_eq!(admin_with_app_key.status(), 403);

    let admin_key = sap_server::admin::bootstrap_sysadmin(&store).await.unwrap();
    let admin_ok: Value = client
        .post(format!("{base}/v1/admin/tenants"))
        .bearer_auth(&admin_key)
        .json(&json!({"name": format!("admin-{suffix}")}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let admin_tenant = admin_ok["id"].as_str().unwrap();

    let admin_app: Value = client
        .post(format!("{base}/v1/admin/apps"))
        .bearer_auth(&admin_key)
        .json(&json!({"tenant_id": admin_tenant, "name": "admin-app"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let admin_app_id = admin_app["id"].as_str().unwrap();

    let issued: Value = client
        .post(format!("{base}/v1/admin/apps/{admin_app_id}/keys"))
        .bearer_auth(&admin_key)
        .json(&json!({"role": "member", "scopes": ["jobs:read"]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let issued_key = issued["key"].as_str().unwrap();
    let issued_list = client
        .get(format!("{base}/v1/recordings"))
        .bearer_auth(issued_key)
        .send()
        .await
        .unwrap();
    assert_eq!(issued_list.status(), 200);

    let revoke = client
        .delete(format!(
            "{base}/v1/admin/keys/{}",
            issued["id"].as_str().unwrap()
        ))
        .bearer_auth(&admin_key)
        .send()
        .await
        .unwrap();
    assert_eq!(revoke.status(), 200);
    let after_revoke = client
        .get(format!("{base}/v1/recordings"))
        .bearer_auth(issued_key)
        .send()
        .await
        .unwrap();
    assert_eq!(after_revoke.status(), 401);

    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}
