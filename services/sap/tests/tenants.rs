use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{ApiKeyId, AppId, TenantId, TenantState};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, all_scopes, generate_api_key, hash_credential};
use sap_store::Store;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

struct TestServer {
    store: Store,
    client: reqwest::Client,
    base: String,
    root: std::path::PathBuf,
    server: tokio::task::JoinHandle<()>,
    _lock: sqlx::pool::PoolConnection<sqlx::Postgres>,
}

async fn setup(lock_id: i64) -> TestServer {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(lock_id)
        .execute(&mut *db_lock)
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("sap-tenant-test-{}", uuid::Uuid::new_v4()));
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
        audit: Default::default(),
        settings: Default::default(),
        email: None,
        scheduling: Default::default(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server =
        tokio::spawn(async move { axum::serve(listener, api::router(state)).await.unwrap() });
    TestServer {
        store,
        client: reqwest::Client::new(),
        base: format!("http://{address}"),
        root,
        server,
        _lock: db_lock,
    }
}

impl TestServer {
    async fn admin_key(&self) -> String {
        sap_server::admin::bootstrap_sysadmin(&self.store)
            .await
            .unwrap()
    }

    async fn create_tenant(&self, admin: &str, name: &str, state: &str) -> Value {
        self.client
            .post(format!("{}/v1/admin/tenants", self.base))
            .bearer_auth(admin)
            .json(&json!({"name": name, "state": state}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn set_state(&self, admin: &str, tenant: &str, state: &str) -> reqwest::Response {
        self.client
            .patch(format!("{}/v1/admin/tenants/{tenant}", self.base))
            .bearer_auth(admin)
            .json(&json!({"state": state}))
            .send()
            .await
            .unwrap()
    }

    async fn create_app(&self, admin: &str, tenant: &str, name: &str) -> (String, String) {
        let created: Value = self
            .client
            .post(format!("{}/v1/admin/apps", self.base))
            .bearer_auth(admin)
            .json(&json!({"tenant_id": tenant, "name": name}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let app_id = created["id"].as_str().unwrap().to_owned();
        self.client
            .post(format!("{}/v1/admin/apps/{app_id}/destinations", self.base))
            .bearer_auth(admin)
            .json(&json!({"name": "local"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let app_key: Value = self
            .client
            .post(format!("{}/v1/admin/apps/{app_id}/keys", self.base))
            .bearer_auth(admin)
            .json(&json!({
                "role": "member",
                "scopes": all_scopes().into_iter().collect::<Vec<_>>()
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        (app_id, app_key["key"].as_str().unwrap().to_owned())
    }

    async fn create_tenant_key(&self, admin: &str, tenant: &str) -> Value {
        self.client
            .post(format!("{}/v1/admin/tenants/{tenant}/keys", self.base))
            .bearer_auth(admin)
            .json(&json!({"role": "tenant_admin", "scopes": ["apps:manage", "usage:read"]}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn cleanup(self) {
        self.server.abort();
        let _ = tokio::fs::remove_dir_all(self.root).await;
    }
}

#[tokio::test]
async fn tenant_lifecycle_credentials_isolation_and_cleanup() {
    let test = setup(424260).await;
    let admin = test.admin_key().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();

    let created = test
        .create_tenant(&admin, &format!("lifecycle-{suffix}"), "pending")
        .await;
    let tenant_id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["state"], "pending");
    let tenant_uuid: uuid::Uuid = tenant_id.parse().unwrap();
    let tenant = TenantId(tenant_uuid);
    assert!(
        test.store
            .tenant_admin_principal(tenant)
            .await
            .unwrap()
            .is_some()
    );
    let defaults: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM quota_policies WHERE tenant_id = $1 AND scope_kind = 'tenant'",
    )
    .bind(tenant_uuid)
    .fetch_one(test.store.pool())
    .await
    .unwrap();
    assert_eq!(
        defaults,
        test.store.tenant_default_limits().await.unwrap().len() as i64
    );

    let tenant_key = test.create_tenant_key(&admin, &tenant_id).await;
    let old_tenant_key = tenant_key["key"].as_str().unwrap().to_owned();
    let old_key_id = tenant_key["id"].as_str().unwrap().to_owned();

    // Pending tenant credentials authenticate but cannot act.
    let pending = test
        .client
        .get(format!("{}/v1/recordings", test.base))
        .bearer_auth(&old_tenant_key)
        .send()
        .await
        .unwrap();
    assert_eq!(pending.status(), 403);

    // Invalid lifecycle transitions are rejected.
    let invalid = test.set_state(&admin, &tenant_id, "suspended").await;
    assert_eq!(invalid.status(), 409);

    let active = test.set_state(&admin, &tenant_id, "active").await;
    assert_eq!(active.status(), 200);
    let active: Value = active.json().await.unwrap();
    assert_eq!(active["state"], "active");

    // Tenant credentials are denied on app and admin routes.
    for (method, path) in [
        (reqwest::Method::GET, "/v1/recordings".to_owned()),
        (reqwest::Method::GET, "/v1/admin/tenants".to_owned()),
    ] {
        let response = test
            .client
            .request(method, format!("{}{path}", test.base))
            .bearer_auth(&old_tenant_key)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403);
    }

    // Rotate with overlap, revoke the old key, then rotate with no overlap.
    let rotated: Value = test
        .client
        .post(format!("{}/v1/admin/keys/{old_key_id}/rotate", test.base))
        .bearer_auth(&admin)
        .json(&json!({"overlap_seconds": 3600}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let new_tenant_key = rotated["key"].as_str().unwrap().to_owned();
    let new_key_id = rotated["id"].as_str().unwrap().to_owned();
    for key in [&old_tenant_key, &new_tenant_key] {
        let response = test
            .client
            .get(format!("{}/v1/admin/tenants", test.base))
            .bearer_auth(key)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403);
    }
    assert_eq!(
        test.client
            .delete(format!("{}/v1/admin/keys/{old_key_id}", test.base))
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        test.client
            .get(format!("{}/v1/admin/tenants", test.base))
            .bearer_auth(&old_tenant_key)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        test.client
            .get(format!("{}/v1/admin/tenants", test.base))
            .bearer_auth(&new_tenant_key)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let immediate: Value = test
        .client
        .post(format!("{}/v1/admin/keys/{new_key_id}/rotate", test.base))
        .bearer_auth(&admin)
        .json(&json!({"overlap_seconds": 0}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        test.client
            .get(format!("{}/v1/admin/tenants", test.base))
            .bearer_auth(&new_tenant_key)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        test.client
            .get(format!("{}/v1/admin/tenants", test.base))
            .bearer_auth(immediate["key"].as_str().unwrap())
            .send()
            .await
            .unwrap()
            .status(),
        403
    );

    let (app_id, app_key) = test
        .create_app(&admin, &tenant_id, &format!("app-{suffix}"))
        .await;

    // Grant credentials cannot use admin routes.
    let recording: Value = test
        .client
        .post(format!("{}/v1/recordings", test.base))
        .bearer_auth(&app_key)
        .json(&json!({
            "source": "live",
            "destination": "local",
            "grant": {"user_ref": "tenant-grant-user"}
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let grant = recording["grant"]["token"].as_str().unwrap().to_owned();
    let recording_id = recording["id"].as_str().unwrap().to_owned();
    assert_eq!(
        test.client
            .get(format!("{}/v1/admin/tenants", test.base))
            .bearer_auth(&grant)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings/{recording_id}", test.base))
            .bearer_auth(&grant)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // Another tenant's app key cannot see this recording.
    let other = test
        .create_tenant(&admin, &format!("other-{suffix}"), "active")
        .await;
    let other_id = other["id"].as_str().unwrap().to_owned();
    let (_other_app, other_key) = test
        .create_app(&admin, &other_id, &format!("other-app-{suffix}"))
        .await;
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings/{recording_id}", test.base))
            .bearer_auth(&other_key)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    // Suspension blocks new work and closes an active live session without deleting it.
    let session: Value = test
        .client
        .post(format!("{}/v1/sessions", test.base))
        .bearer_auth(&app_key)
        .json(&json!({"destination": "local", "draft_mode": "client"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let session_id = session["id"].as_str().unwrap().to_owned();
    let mut request = format!(
        "{}/v1/sessions/{session_id}/stream",
        test.base.replace("http://", "ws://")
    )
    .into_client_request()
    .unwrap();
    request.headers_mut().insert(
        "Authorization",
        format!("Bearer {app_key}").parse().unwrap(),
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    // Consume the initial snapshot.
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Message::Text(text) = message {
            let value: Value = serde_json::from_str(&text).unwrap();
            if value["type"] == "snapshot" {
                break;
            }
        }
    }

    let suspended = test.set_state(&admin, &tenant_id, "suspended").await;
    assert_eq!(suspended.status(), 200);
    let mut closed = false;
    for _ in 0..20 {
        match tokio::time::timeout(Duration::from_secs(2), socket.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => {
                let value: Value = serde_json::from_str(&text).unwrap();
                if value["code"] == "tenant_inactive" {
                    closed = true;
                }
            }
            Ok(Some(Ok(Message::Close(_)))) | Ok(None) => {
                closed = true;
                break;
            }
            Ok(Some(Err(_))) => {
                closed = true;
                break;
            }
            Ok(Some(Ok(_))) => {}
            Err(_) => break,
        }
    }
    assert!(closed, "suspended tenant live session should close");

    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings/{recording_id}", test.base))
            .bearer_auth(&app_key)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let session_still_there: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM sessions WHERE id = $1)")
            .bind(session_id.parse::<uuid::Uuid>().unwrap())
            .fetch_one(test.store.pool())
            .await
            .unwrap();
    assert!(session_still_there);
    let live_tickets: i64 =
        sqlx::query_scalar("SELECT count(*) FROM live_tickets WHERE tenant_id = $1")
            .bind(tenant_uuid)
            .fetch_one(test.store.pool())
            .await
            .unwrap();
    assert_eq!(live_tickets, 0);

    // Reactivation restores access.
    assert_eq!(
        test.set_state(&admin, &tenant_id, "active").await.status(),
        200
    );
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings/{recording_id}", test.base))
            .bearer_auth(&app_key)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // Add a speaker, sample, and transcript plus stored bytes for deletion coverage.
    let speaker: Value = test
        .client
        .post(format!("{}/v1/speakers", test.base))
        .bearer_auth(&app_key)
        .json(&json!({"external_id": format!("speaker-{suffix}")}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let speaker_id: uuid::Uuid = speaker["id"].as_str().unwrap().parse().unwrap();
    let audio: Value = test
        .client
        .post(format!("{}/v1/audio?destination=local", test.base))
        .bearer_auth(&app_key)
        .header("content-type", "audio/wav")
        .body(vec![0_u8; 64])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let audio_id: uuid::Uuid = audio["id"].as_str().unwrap().parse().unwrap();
    let app_uuid: uuid::Uuid = app_id.parse().unwrap();
    sqlx::query(
        "INSERT INTO speaker_samples \
         (id, speaker_id, audio_id, embedding, embedding_model, tenant_id, app_id) \
         VALUES ($1, $2, $3, ARRAY[0.1]::double precision[], 'test', $4, $5)",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(speaker_id)
    .bind(audio_id)
    .bind(tenant_uuid)
    .bind(app_uuid)
    .execute(test.store.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO transcripts \
         (id, session_id, status, content, tenant_id, app_id) \
         VALUES ($1, $2, 'provisional', '{}'::jsonb, $3, $4)",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(session_id.parse::<uuid::Uuid>().unwrap())
    .bind(tenant_uuid)
    .bind(app_uuid)
    .execute(test.store.pool())
    .await
    .unwrap();
    let object_keys: Vec<String> =
        sqlx::query_scalar("SELECT object_key FROM audio_objects WHERE tenant_id = $1")
            .bind(tenant_uuid)
            .fetch_all(test.store.pool())
            .await
            .unwrap();
    assert!(!object_keys.is_empty());
    for key in &object_keys {
        assert!(
            test.root.join(key).exists(),
            "audio object should exist before deletion"
        );
    }
    let usage_before: i64 =
        sqlx::query_scalar("SELECT count(*) FROM usage_records WHERE tenant_id = $1")
            .bind(tenant_uuid)
            .fetch_one(test.store.pool())
            .await
            .unwrap();
    assert!(usage_before > 0);
    let audit_before: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM admin_audit WHERE target_type = 'tenant' AND target_id = $1",
    )
    .bind(&tenant_id)
    .fetch_one(test.store.pool())
    .await
    .unwrap();
    assert!(audit_before > 0);

    let deleted = test
        .client
        .delete(format!("{}/v1/admin/tenants/{tenant_id}", test.base))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), 200);
    let deleted: Value = deleted.json().await.unwrap();
    assert_eq!(deleted["state"], "deleting");

    for key in &object_keys {
        assert!(
            !test.root.join(key).exists(),
            "audio object should be removed"
        );
    }
    for (table, query) in [
        ("apps", "SELECT count(*) FROM apps WHERE tenant_id = $1"),
        (
            "principals",
            "SELECT count(*) FROM principals WHERE tenant_id = $1",
        ),
        (
            "api_keys",
            "SELECT count(*) FROM api_keys k JOIN principals p ON p.id = k.principal_id \
             WHERE p.tenant_id = $1",
        ),
        (
            "recordings",
            "SELECT count(*) FROM recordings WHERE tenant_id = $1",
        ),
        (
            "transcripts",
            "SELECT count(*) FROM transcripts WHERE tenant_id = $1",
        ),
        (
            "sessions",
            "SELECT count(*) FROM sessions WHERE tenant_id = $1",
        ),
        (
            "audio_objects",
            "SELECT count(*) FROM audio_objects WHERE tenant_id = $1",
        ),
        (
            "speakers",
            "SELECT count(*) FROM speakers WHERE tenant_id = $1",
        ),
        (
            "speaker_samples",
            "SELECT count(*) FROM speaker_samples WHERE tenant_id = $1",
        ),
        (
            "quota_policies",
            "SELECT count(*) FROM quota_policies WHERE tenant_id = $1",
        ),
    ] {
        let count: i64 = sqlx::query_scalar(query)
            .bind(tenant_uuid)
            .fetch_one(test.store.pool())
            .await
            .unwrap();
        assert_eq!(count, 0, "{table} should be empty after deletion");
    }
    let usage_after: i64 =
        sqlx::query_scalar("SELECT count(*) FROM usage_records WHERE tenant_id = $1")
            .bind(tenant_uuid)
            .fetch_one(test.store.pool())
            .await
            .unwrap();
    assert_eq!(usage_after, usage_before);
    let audit_after: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM admin_audit WHERE target_type = 'tenant' AND target_id = $1",
    )
    .bind(&tenant_id)
    .fetch_one(test.store.pool())
    .await
    .unwrap();
    assert!(audit_after >= audit_before);
    assert_eq!(
        test.store.get_tenant(tenant).await.unwrap().unwrap().state,
        TenantState::Deleting
    );
    // Old app credential no longer authenticates; deletion can be retried.
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings", test.base))
            .bearer_auth(&app_key)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let retried = test
        .client
        .delete(format!("{}/v1/admin/tenants/{tenant_id}", test.base))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap();
    assert_eq!(retried.status(), 200);

    test.cleanup().await;
}

#[tokio::test]
async fn tenant_defaults_apply_to_new_tenants_and_unlimited_is_explicit() {
    let test = setup(424261).await;
    let admin = test.admin_key().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();

    let original = test.store.tenant_default_limits().await.unwrap();
    let original_rpm = original
        .iter()
        .find(|(dimension, _)| dimension == "requests_per_minute")
        .map(|(_, value)| *value)
        .unwrap();
    test.store
        .set_tenant_default_limit("requests_per_minute", -1)
        .await
        .unwrap();
    assert!(
        test.store
            .set_tenant_default_limit("requests_per_minute", -2)
            .await
            .is_err()
    );

    let created = test
        .create_tenant(&admin, &format!("defaults-{suffix}"), "active")
        .await;
    let tenant = TenantId(created["id"].as_str().unwrap().parse().unwrap());
    let rpm: i64 = sqlx::query_scalar(
        "SELECT limit_value FROM quota_policies \
         WHERE tenant_id = $1 AND scope_kind = 'tenant' AND scope_id = $2 \
           AND dimension = 'requests_per_minute'",
    )
    .bind(tenant.0)
    .bind(tenant.0.to_string())
    .fetch_one(test.store.pool())
    .await
    .unwrap();
    assert_eq!(rpm, -1);

    test.store
        .set_tenant_default_limit("requests_per_minute", original_rpm)
        .await
        .unwrap();
    let created_later = test
        .create_tenant(&admin, &format!("defaults-later-{suffix}"), "active")
        .await;
    let later = TenantId(created_later["id"].as_str().unwrap().parse().unwrap());
    let later_rpm: i64 = sqlx::query_scalar(
        "SELECT limit_value FROM quota_policies \
         WHERE tenant_id = $1 AND scope_kind = 'tenant' AND scope_id = $2 \
           AND dimension = 'requests_per_minute'",
    )
    .bind(later.0)
    .bind(later.0.to_string())
    .fetch_one(test.store.pool())
    .await
    .unwrap();
    assert_eq!(later_rpm, original_rpm);
    let rpm_still_unlimited: i64 = sqlx::query_scalar(
        "SELECT limit_value FROM quota_policies \
         WHERE tenant_id = $1 AND scope_kind = 'tenant' AND scope_id = $2 \
           AND dimension = 'requests_per_minute'",
    )
    .bind(tenant.0)
    .bind(tenant.0.to_string())
    .fetch_one(test.store.pool())
    .await
    .unwrap();
    assert_eq!(rpm_still_unlimited, -1);

    test.cleanup().await;
}

#[tokio::test]
async fn bootstrap_first_tenant_uses_the_shared_creation_path() {
    let test = setup(424262).await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tenant =
        sap_server::admin::bootstrap_first_tenant(&test.store, &format!("single-{suffix}"))
            .await
            .unwrap();
    assert_eq!(tenant.state, TenantState::Active);
    assert!(
        test.store
            .tenant_admin_principal(tenant.id)
            .await
            .unwrap()
            .is_some()
    );
    let defaults = test.store.tenant_default_limits().await.unwrap();
    let policies: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM quota_policies \
         WHERE tenant_id = $1 AND scope_kind = 'tenant' AND scope_id = $2",
    )
    .bind(tenant.id.0)
    .bind(tenant.id.to_string())
    .fetch_one(test.store.pool())
    .await
    .unwrap();
    assert_eq!(policies, defaults.len() as i64);

    // Direct store creation continues to produce a usable active tenant.
    let direct = TenantId::new();
    test.store
        .create_tenant(direct, &format!("direct-{suffix}"))
        .await
        .unwrap();
    assert!(test.store.tenant_is_active(direct).await.unwrap());
    let app = AppId::new();
    let principal = test
        .store
        .create_app(app, direct, &format!("direct-app-{suffix}"))
        .await
        .unwrap();
    let secret = generate_api_key("sapk_");
    test.store
        .create_api_key(
            ApiKeyId::new(),
            principal,
            &hash_credential(&secret),
            "member",
            &[],
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings", test.base))
            .bearer_auth(&secret)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    test.cleanup().await;
}
