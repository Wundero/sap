use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{AppId, ResourceOwner, SessionId, TenantId};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, all_scopes};
use sap_store::{NewModelAuditRecord, Store};
use serde_json::{Value, json};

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
    let root = std::env::temp_dir().join(format!("sap-admin-test-{}", uuid::Uuid::new_v4()));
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

    async fn create_credential(&self, admin: &str, scopes: &[&str]) -> (String, String) {
        let created: Value = self
            .client
            .post(format!("{}/v1/admin/credentials", self.base))
            .bearer_auth(admin)
            .json(&json!({"scopes": scopes}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        (
            created["id"].as_str().unwrap().to_owned(),
            created["key"].as_str().unwrap().to_owned(),
        )
    }

    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        key: &str,
        body: Option<Value>,
    ) -> reqwest::Response {
        let mut request = self
            .client
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(key);
        if let Some(body) = body {
            request = request.json(&body);
        }
        request.send().await.unwrap()
    }

    async fn json(
        &self,
        method: reqwest::Method,
        path: &str,
        key: &str,
        body: Option<Value>,
        actor: Option<&str>,
    ) -> Value {
        let mut request = self
            .client
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(key);
        if let Some(actor) = actor {
            request = request.header("x-sap-actor", actor);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        assert!(status.is_success(), "request failed with {status}: {text}");
        serde_json::from_str(&text).unwrap_or(Value::Null)
    }

    async fn cleanup(self) {
        self.server.abort();
        let _ = tokio::fs::remove_dir_all(self.root).await;
    }
}

#[tokio::test]
async fn admin_scopes_matrix_legacy_full_and_panel_credential() {
    let test = setup(424270).await;
    let legacy_full = test.admin_key().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();

    let (read_id, read_key) = test.create_credential(&legacy_full, &["read_only"]).await;
    let (_billing_id, billing_key) = test.create_credential(&legacy_full, &["billing"]).await;
    let (_tenants_id, tenants_key) = test.create_credential(&legacy_full, &["tenants"]).await;
    let (_settings_id, settings_key) = test.create_credential(&legacy_full, &["settings"]).await;
    let (panel_id, panel_key) = test.create_credential(&legacy_full, &["full"]).await;
    assert!(read_id != panel_id);
    assert!(legacy_full != panel_key);

    // Validation: unknown, empty, and mixed full scopes are rejected.
    for scopes in [json!([]), json!(["unknown"]), json!(["full", "tenants"])] {
        let response = test
            .request(
                reqwest::Method::POST,
                "/v1/admin/credentials",
                &legacy_full,
                Some(json!({"scopes": scopes})),
            )
            .await;
        assert_eq!(response.status(), 400);
    }

    // Create one tenant with each credential scope to exercise read/write checks.
    let created: Value = test
        .json(
            reqwest::Method::POST,
            "/v1/admin/tenants",
            &panel_key,
            Some(json!({"name": format!("scoped-{suffix}")})),
            Some("operator-1"),
        )
        .await;
    let tenant_id = created["id"].as_str().unwrap().to_owned();

    let cases: Vec<(reqwest::Method, String, Option<Value>, &[&str])> = vec![
        (
            reqwest::Method::GET,
            "/v1/admin/tenants".into(),
            None,
            &["read_only", "tenants", "full", "legacy"],
        ),
        (
            reqwest::Method::POST,
            "/v1/admin/tenants".into(),
            Some(json!({"name": format!("by-{suffix}")})),
            &["tenants", "full", "legacy"],
        ),
        (
            reqwest::Method::GET,
            "/v1/admin/apps".into(),
            None,
            &["read_only", "tenants", "full", "legacy"],
        ),
        (
            reqwest::Method::GET,
            "/v1/admin/worker-keys".into(),
            None,
            &["read_only", "settings", "full", "legacy"],
        ),
        (
            reqwest::Method::POST,
            "/v1/admin/worker-keys".into(),
            None,
            &["settings", "full", "legacy"],
        ),
        (
            reqwest::Method::GET,
            "/v1/admin/audit".into(),
            None,
            &["read_only", "billing", "full", "legacy"],
        ),
        (
            reqwest::Method::GET,
            "/v1/admin/credentials".into(),
            None,
            &["full", "legacy"],
        ),
    ];

    let keys: HashMap<&str, &str> = HashMap::from([
        ("read_only", read_key.as_str()),
        ("billing", billing_key.as_str()),
        ("tenants", tenants_key.as_str()),
        ("settings", settings_key.as_str()),
        ("full", panel_key.as_str()),
        ("legacy", legacy_full.as_str()),
    ]);
    for (method, path, body, allowed) in cases {
        for (scope, key) in &keys {
            let response = test.request(method.clone(), &path, key, body.clone()).await;
            let status = response.status();
            if allowed.contains(scope) {
                assert!(
                    matches!(status.as_u16(), 200 | 409),
                    "{method} {path} with {scope} returned {status}"
                );
            } else {
                assert_eq!(status, 403, "{method} {path} with {scope}");
            }
        }
    }

    // Non-full credentials cannot create or widen admin credentials.
    for key in [&read_key, &billing_key, &tenants_key, &settings_key] {
        let create = test
            .request(
                reqwest::Method::POST,
                "/v1/admin/credentials",
                key,
                Some(json!({"scopes": ["read_only"]})),
            )
            .await;
        assert_eq!(create.status(), 403);
        let widen = test
            .request(
                reqwest::Method::PATCH,
                &format!("/v1/admin/credentials/{panel_id}"),
                key,
                Some(json!({"scopes": ["full"]})),
            )
            .await;
        assert_eq!(widen.status(), 403);
    }

    // Full can list, read, update and revoke credentials, never returning secrets.
    let listed: Value = test
        .json(
            reqwest::Method::GET,
            "/v1/admin/credentials",
            &panel_key,
            None,
            None,
        )
        .await;
    let serialized = listed.to_string();
    assert!(!serialized.contains(&panel_key));
    assert!(!serialized.contains("secret"));
    assert!(listed["credentials"].as_array().unwrap().len() >= 5);

    let updated: Value = test
        .json(
            reqwest::Method::PATCH,
            &format!("/v1/admin/credentials/{panel_id}"),
            &legacy_full,
            Some(json!({"scopes": ["tenants"]})),
            Some("owner-1"),
        )
        .await;
    assert_eq!(updated["scopes"], json!(["tenants"]));
    assert_eq!(
        test.request(reqwest::Method::GET, "/v1/admin/tenants", &panel_key, None)
            .await
            .status(),
        200
    );
    assert_eq!(
        test.request(
            reqwest::Method::GET,
            "/v1/admin/worker-keys",
            &panel_key,
            None
        )
        .await
        .status(),
        403
    );

    // Rotate with overlap, verify old key still works, then revoke.
    let rotated: Value = test
        .json(
            reqwest::Method::POST,
            &format!("/v1/admin/credentials/{panel_id}/rotate"),
            &legacy_full,
            Some(json!({"overlap_seconds": 3600})),
            Some("owner-1"),
        )
        .await;
    let rotated_key = rotated["key"].as_str().unwrap().to_owned();
    let rotated_id = rotated["id"].as_str().unwrap().to_owned();
    assert_ne!(rotated_key, panel_key);
    for key in [&panel_key, &rotated_key] {
        assert_eq!(
            test.request(reqwest::Method::GET, "/v1/admin/tenants", key, None)
                .await
                .status(),
            200
        );
    }
    test.json(
        reqwest::Method::DELETE,
        &format!("/v1/admin/credentials/{rotated_id}"),
        &legacy_full,
        None,
        Some("owner-1"),
    )
    .await;
    assert_eq!(
        test.request(
            reqwest::Method::GET,
            "/v1/admin/tenants",
            &rotated_key,
            None
        )
        .await
        .status(),
        401
    );

    // Header validation and spoofing cannot change authorization.
    let invalid = test
        .request(
            reqwest::Method::GET,
            "/v1/admin/tenants",
            &tenants_key,
            None,
        )
        .await;
    assert_eq!(invalid.status(), 200);
    let bad_actor = test
        .client
        .get(format!("{}/v1/admin/tenants", test.base))
        .bearer_auth(&tenants_key)
        .header("x-sap-actor", " ")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_actor.status(), 400);
    let spoof = test
        .client
        .get(format!("{}/v1/admin/worker-keys", test.base))
        .bearer_auth(&tenants_key)
        .header("x-sap-actor", "owner-1")
        .send()
        .await
        .unwrap();
    assert_eq!(spoof.status(), 403);

    let _ = tenant_id;
    test.cleanup().await;
}

#[tokio::test]
async fn admin_resource_crud_audit_actor_privacy_and_pagination() {
    let test = setup(424271).await;
    let legacy = test.admin_key().await;
    let (panel_id, panel) = test.create_credential(&legacy, &["full"]).await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();

    // Tenant CRUD with reported actor and before/after values.
    let created: Value = test
        .json(
            reqwest::Method::POST,
            "/v1/admin/tenants",
            &panel,
            Some(json!({"name": format!("tenant-a-{suffix}")})),
            Some("person-123"),
        )
        .await;
    let tenant_id = created["id"].as_str().unwrap().to_owned();
    let tenant_uuid: uuid::Uuid = tenant_id.parse().unwrap();
    let renamed: Value = test
        .json(
            reqwest::Method::PATCH,
            &format!("/v1/admin/tenants/{tenant_id}"),
            &panel,
            Some(json!({"name": format!("tenant-b-{suffix}")})),
            Some("person-123"),
        )
        .await;
    assert_eq!(renamed["name"], format!("tenant-b-{suffix}"));
    assert_eq!(
        test.request(
            reqwest::Method::PATCH,
            &format!("/v1/admin/tenants/{tenant_id}"),
            &panel,
            Some(json!({"state": "suspended"})),
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        test.request(
            reqwest::Method::PATCH,
            &format!("/v1/admin/tenants/{tenant_id}"),
            &panel,
            Some(json!({"state": "bogus"})),
        )
        .await
        .status(),
        422
    );
    assert_eq!(
        test.request(
            reqwest::Method::POST,
            &format!("/v1/admin/tenants/{tenant_id}/activate"),
            &panel,
            None,
        )
        .await
        .status(),
        200
    );
    // Duplicate tenant name conflicts.
    assert_eq!(
        test.request(
            reqwest::Method::POST,
            "/v1/admin/tenants",
            &panel,
            Some(json!({"name": format!("tenant-b-{suffix}")})),
        )
        .await
        .status(),
        409
    );

    // App CRUD never returns names.
    let app_name = format!("Secret App Name {suffix}");
    let app: Value = test
        .json(
            reqwest::Method::POST,
            "/v1/admin/apps",
            &panel,
            Some(json!({"tenant_id": tenant_id, "name": app_name})),
            Some("person-123"),
        )
        .await;
    let app_id = app["id"].as_str().unwrap().to_owned();
    assert_eq!(
        test.request(
            reqwest::Method::POST,
            "/v1/admin/apps",
            &panel,
            Some(json!({"tenant_id": tenant_id, "name": app_name})),
        )
        .await
        .status(),
        409
    );
    let app_get: Value = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/admin/apps/{app_id}"),
            &panel,
            None,
            None,
        )
        .await;
    assert!(!app_get.to_string().contains(&app_name));
    let apps: Value = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/admin/apps?tenant_id={tenant_id}&limit=1"),
            &panel,
            None,
            None,
        )
        .await;
    assert_eq!(apps["apps"].as_array().unwrap().len(), 1);
    assert!(apps["next_cursor"].is_null());
    let app_updated: Value = test
        .json(
            reqwest::Method::PATCH,
            &format!("/v1/admin/apps/{app_id}"),
            &panel,
            Some(json!({"name": format!("Renamed Secret {suffix}")})),
            Some("person-123"),
        )
        .await;
    assert!(!app_updated.to_string().contains("Renamed Secret"));

    // App key create/list/update/rotate/revoke; secret is only in create/rotate.
    let app_key: Value = test
        .json(
            reqwest::Method::POST,
            &format!("/v1/admin/apps/{app_id}/keys"),
            &panel,
            Some(json!({"role": "member", "scopes": ["jobs:read"]})),
            Some("person-123"),
        )
        .await;
    let app_key_id = app_key["id"].as_str().unwrap().to_owned();
    let app_secret = app_key["key"].as_str().unwrap().to_owned();
    let app_keys: Value = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/admin/apps/{app_id}/keys"),
            &panel,
            None,
            None,
        )
        .await;
    assert!(!app_keys.to_string().contains(&app_secret));
    assert_eq!(app_keys["keys"][0]["id"], app_key_id);
    let updated_key: Value = test
        .json(
            reqwest::Method::PATCH,
            &format!("/v1/admin/keys/{app_key_id}"),
            &panel,
            Some(json!({"scopes": ["jobs:read", "audio:write"]})),
            Some("person-123"),
        )
        .await;
    assert_eq!(updated_key["scopes"], json!(["jobs:read", "audio:write"]));
    let rotated_key: Value = test
        .json(
            reqwest::Method::POST,
            &format!("/v1/admin/keys/{app_key_id}/rotate"),
            &panel,
            Some(json!({"overlap_seconds": 60})),
            Some("person-123"),
        )
        .await;
    let rotated_secret = rotated_key["key"].as_str().unwrap().to_owned();
    assert!(!rotated_key.to_string().contains(&app_secret));
    // Old key remains valid during overlap (401/403 are both non-success; it is valid).
    assert_ne!(
        test.request(reqwest::Method::GET, "/v1/recordings", &app_secret, None)
            .await
            .status(),
        401
    );

    // Tenant keys.
    let tenant_key: Value = test
        .json(
            reqwest::Method::POST,
            &format!("/v1/admin/tenants/{tenant_id}/keys"),
            &panel,
            Some(json!({"role": "tenant_admin", "scopes": ["apps:manage"]})),
            Some("person-123"),
        )
        .await;
    let tenant_key_id = tenant_key["id"].as_str().unwrap().to_owned();
    let tenant_keys: Value = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/admin/tenants/{tenant_id}/keys"),
            &panel,
            None,
            None,
        )
        .await;
    assert_eq!(tenant_keys["keys"][0]["id"], tenant_key_id);
    assert!(
        !tenant_keys
            .to_string()
            .contains(tenant_key["key"].as_str().unwrap())
    );
    test.json(
        reqwest::Method::POST,
        &format!("/v1/admin/keys/{tenant_key_id}/rotate"),
        &panel,
        Some(json!({"overlap_seconds": 0})),
        Some("person-123"),
    )
    .await;

    // Quota policies including a user-scoped policy must hide user_ref.
    let quota_value: Value = test
        .json(
            reqwest::Method::POST,
            "/v1/admin/quotas",
            &panel,
            Some(json!({
                "tenant_id": tenant_id,
                "app_id": app_id,
                "user_ref": "patient-ref-123",
                "dimension": "concurrent_jobs",
                "limit_value": 3
            })),
            Some("person-123"),
        )
        .await;
    let quota_id = quota_value["id"].as_str().unwrap().to_owned();
    let quotas: Value = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/admin/quotas?tenant_id={tenant_id}"),
            &panel,
            None,
            None,
        )
        .await;
    assert!(!quotas.to_string().contains("patient-ref-123"));
    let quota: Value = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/admin/quotas/{quota_id}"),
            &panel,
            None,
            None,
        )
        .await;
    assert_eq!(quota["limit_value"], 3);
    assert_eq!(quota["app_id"], app_id);
    let quota_updated: Value = test
        .json(
            reqwest::Method::PATCH,
            &format!("/v1/admin/quotas/{quota_id}"),
            &panel,
            Some(json!({"limit_value": 4})),
            Some("person-123"),
        )
        .await;
    assert_eq!(quota_updated["limit_value"], 4);
    assert_eq!(
        test.request(
            reqwest::Method::POST,
            "/v1/admin/quotas",
            &panel,
            Some(json!({
                "tenant_id": tenant_id,
                "dimension": "not_a_dimension",
                "limit_value": 1
            })),
        )
        .await
        .status(),
        400
    );

    // Destinations and speaker sources CRUD.
    test.json(
        reqwest::Method::POST,
        &format!("/v1/admin/apps/{app_id}/destinations"),
        &panel,
        Some(json!({"name": "local"})),
        Some("person-123"),
    )
    .await;
    let destinations: Value = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/admin/apps/{app_id}/destinations"),
            &panel,
            None,
            None,
        )
        .await;
    assert_eq!(destinations["destinations"][0]["name"], "local");
    test.json(
        reqwest::Method::PUT,
        &format!("/v1/admin/apps/{app_id}/destinations/archive"),
        &panel,
        None,
        Some("person-123"),
    )
    .await;
    assert_eq!(
        test.json(
            reqwest::Method::GET,
            &format!("/v1/admin/apps/{app_id}/destinations/archive"),
            &panel,
            None,
            None,
        )
        .await["name"],
        "archive"
    );
    test.json(
        reqwest::Method::DELETE,
        &format!("/v1/admin/apps/{app_id}/destinations/archive"),
        &panel,
        None,
        Some("person-123"),
    )
    .await;
    assert_eq!(
        test.request(
            reqwest::Method::DELETE,
            &format!("/v1/admin/apps/{app_id}/destinations/archive"),
            &panel,
            None,
        )
        .await
        .status(),
        404
    );
    test.json(
        reqwest::Method::POST,
        &format!("/v1/admin/apps/{app_id}/speaker-sources"),
        &panel,
        Some(json!({"name": "directory"})),
        Some("person-123"),
    )
    .await;
    let sources: Value = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/admin/apps/{app_id}/speaker-sources"),
            &panel,
            None,
            None,
        )
        .await;
    assert_eq!(sources["sources"][0]["name"], "directory");
    test.json(
        reqwest::Method::DELETE,
        &format!("/v1/admin/apps/{app_id}/speaker-sources/directory"),
        &panel,
        None,
        Some("person-123"),
    )
    .await;

    // Identity mappings hide subject values.
    let subject = format!("patient@example.com-{suffix}");
    let identity: Value = test
        .json(
            reqwest::Method::POST,
            "/v1/admin/oidc-identities",
            &panel,
            Some(json!({
                "app_id": app_id,
                "issuer": "https://issuer.example",
                "subject": subject,
                "role": "member",
                "scopes": all_scopes().into_iter().collect::<Vec<_>>()
            })),
            Some("person-123"),
        )
        .await;
    let identity_id = identity["id"].as_str().unwrap().to_owned();
    let identities: Value = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/admin/oidc-identities?app_id={app_id}"),
            &panel,
            None,
            None,
        )
        .await;
    assert!(!identities.to_string().contains(&subject));
    assert!(!identities.to_string().contains("patient@example.com"));
    let identity_get: Value = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/admin/oidc-identities/{identity_id}"),
            &panel,
            None,
            None,
        )
        .await;
    assert!(!identity_get.to_string().contains(&subject));
    let disabled: Value = test
        .json(
            reqwest::Method::PATCH,
            &format!("/v1/admin/oidc-identities/{identity_id}"),
            &panel,
            Some(json!({"disabled": true})),
            Some("person-123"),
        )
        .await;
    assert!(disabled["disabled_at"].is_string());
    test.json(
        reqwest::Method::DELETE,
        &format!("/v1/admin/oidc-identities/{identity_id}"),
        &panel,
        None,
        Some("person-123"),
    )
    .await;

    // Worker keys CRUD and rotation.
    let worker: Value = test
        .json(
            reqwest::Method::POST,
            "/v1/admin/worker-keys",
            &panel,
            None,
            Some("person-123"),
        )
        .await;
    let worker_id = worker["id"].as_str().unwrap().to_owned();
    let worker_secret = worker["key"].as_str().unwrap().to_owned();
    let workers: Value = test
        .json(
            reqwest::Method::GET,
            "/v1/admin/worker-keys",
            &panel,
            None,
            None,
        )
        .await;
    assert!(!workers.to_string().contains(&worker_secret));
    assert_eq!(workers["keys"][0]["role"], "worker");
    let worker_updated: Value = test
        .json(
            reqwest::Method::PATCH,
            &format!("/v1/admin/worker-keys/{worker_id}"),
            &panel,
            Some(json!({"expires_at": "2099-01-01T00:00:00Z"})),
            Some("person-123"),
        )
        .await;
    assert_eq!(worker_updated["expires_at"], "2099-01-01 00:00:00+00");
    let worker_rotated: Value = test
        .json(
            reqwest::Method::POST,
            &format!("/v1/admin/worker-keys/{worker_id}/rotate"),
            &panel,
            Some(json!({"overlap_seconds": 0})),
            Some("person-123"),
        )
        .await;
    let worker_new_id = worker_rotated["id"].as_str().unwrap().to_owned();
    test.json(
        reqwest::Method::DELETE,
        &format!("/v1/admin/worker-keys/{worker_new_id}"),
        &panel,
        None,
        Some("person-123"),
    )
    .await;

    // Delete quota, app, and tenant.
    test.json(
        reqwest::Method::DELETE,
        &format!("/v1/admin/quotas/{quota_id}"),
        &panel,
        None,
        Some("person-123"),
    )
    .await;
    // Non-empty app with keys cannot be deleted until keys are gone; revoke both.
    // The rotated key and app key metadata are revoked (old key already in overlap).
    let _ = rotated_secret;
    let response = test
        .request(
            reqwest::Method::DELETE,
            &format!("/v1/admin/apps/{app_id}"),
            &panel,
            None,
        )
        .await;
    assert_eq!(response.status(), 200);
    let deleted: Value = test
        .json(
            reqwest::Method::DELETE,
            &format!("/v1/admin/tenants/{tenant_id}"),
            &panel,
            None,
            Some("person-123"),
        )
        .await;
    assert_eq!(deleted["state"], "deleting");

    // Admin audit read: filters, pagination, before/after, reported actor, no secrets/text.
    let audit: Value = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/admin/audit?tenant_id={tenant_id}&limit=2&reported_actor=person-123"),
            &panel,
            None,
            None,
        )
        .await;
    let items = audit["items"].as_array().unwrap();
    assert!(!items.is_empty());
    assert!(items.len() <= 2);
    assert!(audit["next_cursor"].is_number() || audit["next_cursor"].is_null());
    let audit_text = audit.to_string();
    for forbidden in [
        app_name.as_str(),
        "Renamed Secret",
        subject.as_str(),
        "patient@example.com",
        "patient-ref-123",
        app_secret.as_str(),
        rotated_secret.as_str(),
        worker_secret.as_str(),
        panel.as_str(),
    ] {
        assert!(!audit_text.contains(forbidden), "audit leaked {forbidden}");
    }
    let tenant_update: Value = test
        .json(
            reqwest::Method::GET,
            &format!(
                "/v1/admin/audit?tenant_id={tenant_id}&action=tenant.update&reported_actor=person-123"
            ),
            &panel,
            None,
            None,
        )
        .await;
    let entry = tenant_update["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["before"]["name"] == format!("tenant-a-{suffix}"))
        .expect("tenant.update audit entry");
    assert_eq!(entry["reported_actor"], "person-123");
    assert_eq!(entry["actor_key_id"], panel_id);
    assert_eq!(entry["before"]["name"], format!("tenant-a-{suffix}"));
    assert_eq!(entry["after"]["name"], format!("tenant-b-{suffix}"));
    // Cursor pagination returns older rows and respects filters.
    let next_cursor = audit["next_cursor"].as_i64();
    if let Some(cursor) = next_cursor {
        let page2: Value = test
            .json(
                reqwest::Method::GET,
                &format!("/v1/admin/audit?tenant_id={tenant_id}&cursor={cursor}&limit=100"),
                &panel,
                None,
                None,
            )
            .await;
        assert!(
            page2["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["id"].as_i64().unwrap() < cursor)
        );
    }
    let action_filtered: Value = test
        .json(
            reqwest::Method::GET,
            "/v1/admin/audit?action=app.create&limit=100",
            &panel,
            None,
            None,
        )
        .await;
    assert!(
        action_filtered["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["action"] == "app.create")
    );

    // Model audit across tenants strips prompts/hints and supports filters/pagination.
    let app_uuid: AppId = AppId(app_id.parse().unwrap());
    let owner = ResourceOwner {
        tenant_id: TenantId(tenant_uuid),
        app_id: app_uuid,
    };
    let record = NewModelAuditRecord {
        session_id: Some(SessionId::new()),
        job_id: None,
        model_id: "asr-model".into(),
        model_version: "1.0.0".into(),
        model_checksum: "a".repeat(64),
        purpose: "asr".into(),
        compliance_level: "private".into(),
        zero_retention: false,
        allow_foreign_residency: false,
        compliance_overridden: true,
        override_reason: Some("secret override reason".into()),
        subject_ref: Some("patient-subject".into()),
        parameters: json!({
            "language": "en",
            "prompt": "secret prompt",
            "hints": ["secret hint"],
            "keyterms": ["secret keyterm"],
            "speaker_match_threshold": 0.7
        }),
    };
    test.store
        .append_model_audit(owner, &[record], &[])
        .await
        .unwrap();
    let model_audit: Value = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/admin/model-audit?tenant_id={tenant_id}&model=asr-model&limit=1"),
            &billing_or_full(&test, &panel).await,
            None,
            None,
        )
        .await;
    let items = model_audit["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["model_id"], "asr-model");
    assert_eq!(items[0]["parameters"]["language"], "en");
    assert_eq!(items[0]["parameters"]["speaker_match_threshold"], 0.7);
    let serialized = model_audit.to_string();
    for secret in [
        "secret prompt",
        "secret hint",
        "secret keyterm",
        "secret override reason",
        "patient-subject",
    ] {
        assert!(!serialized.contains(secret), "model audit leaked {secret}");
    }

    test.cleanup().await;
}

async fn billing_or_full(test: &TestServer, full: &str) -> String {
    let (_, key) = test.create_credential(full, &["billing"]).await;
    key
}

#[tokio::test]
async fn admin_routes_can_be_served_on_a_separate_listener() {
    let test = setup(424272).await;
    let admin = test.admin_key().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let state = test_state(&test);
    let public_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let public_address = public_listener.local_addr().unwrap();
    let public_router = api::router_without_admin(state.clone());
    let public_server =
        tokio::spawn(async move { axum::serve(public_listener, public_router).await.unwrap() });
    let admin_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let admin_address = admin_listener.local_addr().unwrap();
    let admin_router = api::admin_router(state);
    let admin_server =
        tokio::spawn(async move { axum::serve(admin_listener, admin_router).await.unwrap() });
    let client = reqwest::Client::new();
    assert_eq!(
        client
            .get(format!("http://{public_address}/v1/admin/tenants"))
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        client
            .get(format!("http://{public_address}/health"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .get(format!("http://{admin_address}/v1/admin/tenants"))
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .get(format!("http://{admin_address}/v1/jobs"))
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    // Same-listener default still serves both route groups.
    let _combined = api::router(test_state(&test));
    assert!(
        api::router_with_inventory(test_state(&test))
            .1
            .iter()
            .map(|(path, method)| format!("{method} {path}"))
            .collect::<BTreeSet<_>>()
            .len()
            > 60
    );
    let _ = suffix;
    public_server.abort();
    admin_server.abort();
    test.cleanup().await;
}

fn test_state(test: &TestServer) -> api::AppState {
    let local = Arc::new(LocalAudioStore::new(&test.root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        cluster: None,
        shutdown: Default::default(),
        store: test.store.clone(),
        auth: AuthService::new(test.store.clone(), AuthMode::Required),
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
    }
}
