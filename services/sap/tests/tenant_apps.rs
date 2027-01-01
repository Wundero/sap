use std::collections::HashMap;
use std::sync::Arc;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, all_scopes};
use sap_store::Store;
use serde_json::{Value, json};

struct TestServer {
    store: Store,
    client: reqwest::Client,
    base: String,
    root: std::path::PathBuf,
    server: tokio::task::JoinHandle<()>,
    _lock: sqlx::pool::PoolConnection<sqlx::Postgres>,
}

impl TestServer {
    async fn admin_key(&self) -> String {
        sap_server::admin::bootstrap_sysadmin(&self.store)
            .await
            .unwrap()
    }

    async fn create_tenant(&self, admin: &str, name: &str) -> String {
        let created: Value = self
            .client
            .post(format!("{}/v1/admin/tenants", self.base))
            .bearer_auth(admin)
            .json(&json!({"name": name, "state": "active"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        created["id"].as_str().unwrap().to_owned()
    }

    async fn create_tenant_key(&self, admin: &str, tenant_id: &str, scopes: &[String]) -> String {
        let created: Value = self
            .client
            .post(format!("{}/v1/admin/tenants/{tenant_id}/keys", self.base))
            .bearer_auth(admin)
            .json(&json!({"role": "tenant_admin", "scopes": scopes}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        created["key"].as_str().unwrap().to_owned()
    }

    async fn create_admin_app(&self, admin: &str, tenant_id: &str, name: &str) -> String {
        let created: Value = self
            .client
            .post(format!("{}/v1/admin/apps", self.base))
            .bearer_auth(admin)
            .json(&json!({"tenant_id": tenant_id, "name": name}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        created["id"].as_str().unwrap().to_owned()
    }

    async fn allow_destination(&self, admin: &str, app_id: &str, name: &str) {
        self.client
            .post(format!("{}/v1/admin/apps/{app_id}/destinations", self.base))
            .bearer_auth(admin)
            .json(&json!({"name": name}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }

    async fn allow_speaker_source(&self, admin: &str, app_id: &str, name: &str) {
        self.client
            .post(format!(
                "{}/v1/admin/apps/{app_id}/speaker-sources",
                self.base
            ))
            .bearer_auth(admin)
            .json(&json!({"name": name}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }

    async fn cleanup(self) {
        self.server.abort();
        let _ = tokio::fs::remove_dir_all(self.root).await;
    }
}

async fn setup(lock_id: i64) -> TestServer {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect_with_webhook_key(&url, Some([7; 32]))
        .await
        .unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(lock_id)
        .execute(&mut *db_lock)
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("sap-tenant-apps-{}", uuid::Uuid::new_v4()));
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

fn all_scope_vec() -> Vec<String> {
    let mut scopes: Vec<String> = all_scopes().into_iter().collect();
    scopes.sort();
    scopes
}

#[tokio::test]
async fn tenant_apps_crud_isolation_confirmation_and_audit_history() {
    let test = setup(424270).await;
    let admin = test.admin_key().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tenant_a = test
        .create_tenant(&admin, &format!("tenant-a-{suffix}"))
        .await;
    let tenant_b = test
        .create_tenant(&admin, &format!("tenant-b-{suffix}"))
        .await;
    let key_a = test
        .create_tenant_key(&admin, &tenant_a, &all_scope_vec())
        .await;
    let key_b = test
        .create_tenant_key(&admin, &tenant_b, &all_scope_vec())
        .await;
    let narrow_apps = test
        .create_tenant_key(&admin, &tenant_a, &["apps:manage".into()])
        .await;
    let usage_only = test
        .create_tenant_key(&admin, &tenant_a, &["usage:read".into()])
        .await;

    // Creates are idempotent and conflicting reuse is rejected.
    let first = test
        .client
        .post(format!("{}/v1/apps", test.base))
        .bearer_auth(&key_a)
        .header("idempotency-key", "app-create")
        .json(&json!({"name": format!("app-a-{suffix}")}))
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), 200);
    let first: Value = first.json().await.unwrap();
    let app_a = first["id"].as_str().unwrap().to_owned();
    assert_eq!(first["version"], 1);
    let replay: Value = test
        .client
        .post(format!("{}/v1/apps", test.base))
        .bearer_auth(&key_a)
        .header("idempotency-key", "app-create")
        .json(&json!({"name": format!("app-a-{suffix}")}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay["id"], first["id"]);
    let conflict = test
        .client
        .post(format!("{}/v1/apps", test.base))
        .bearer_auth(&key_a)
        .header("idempotency-key", "app-create")
        .json(&json!({"name": format!("different-{suffix}")}))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), 409);
    let duplicate = test
        .client
        .post(format!("{}/v1/apps", test.base))
        .bearer_auth(&key_a)
        .json(&json!({"name": format!("app-a-{suffix}")}))
        .send()
        .await
        .unwrap();
    assert_eq!(duplicate.status(), 409);

    // Narrow scope cannot create an app; app credentials, grants, and OAuth tokens cannot use tenant routes.
    assert_eq!(
        test.client
            .post(format!("{}/v1/apps", test.base))
            .bearer_auth(&usage_only)
            .json(&json!({"name": format!("forbidden-{suffix}")}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let app_key: Value = test
        .client
        .post(format!("{}/v1/apps/{app_a}/keys", test.base))
        .bearer_auth(&narrow_apps)
        .json(&json!({"role": "viewer"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let app_secret = app_key["key"].as_str().unwrap().to_owned();
    for path in ["/v1/apps", "/v1/limits", "/v1/management-history"] {
        assert_eq!(
            test.client
                .get(format!("{}{path}", test.base))
                .bearer_auth(&app_secret)
                .send()
                .await
                .unwrap()
                .status(),
            403,
            "app key reached {path}"
        );
    }
    // Grant credentials are app credentials too and cannot use tenant routes.
    test.allow_destination(&admin, &app_a, "local").await;
    test.allow_speaker_source(&admin, &app_a, "external").await;
    let member_key: Value = test
        .client
        .post(format!("{}/v1/apps/{app_a}/keys", test.base))
        .bearer_auth(&key_a)
        .json(&json!({"role": "member", "scopes": ["audio:write", "live:use"]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let member_secret = member_key["key"].as_str().unwrap().to_owned();
    let recording: Value = test
        .client
        .post(format!("{}/v1/recordings", test.base))
        .bearer_auth(&member_secret)
        .json(&json!({
            "source": "live",
            "destination": "local",
            "grant": {"user_ref": "tenant-app-user"}
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let grant_token = recording["grant"]["token"].as_str().unwrap();
    assert_eq!(
        test.client
            .get(format!("{}/v1/apps", test.base))
            .bearer_auth(grant_token)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );

    // Cross-tenant reads and updates behave as missing.
    assert_eq!(
        test.client
            .get(format!("{}/v1/apps/{app_a}", test.base))
            .bearer_auth(&key_b)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        test.client
            .patch(format!("{}/v1/apps/{app_a}", test.base))
            .bearer_auth(&key_b)
            .json(&json!({"name": "hijack", "expected_version": 1}))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    // Conditional update detects stale versions.
    let updated: Value = test
        .client
        .patch(format!("{}/v1/apps/{app_a}", test.base))
        .bearer_auth(&key_a)
        .json(&json!({"name": format!("app-a-renamed-{suffix}"), "expected_version": 1}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated["version"], 2);
    assert_eq!(updated["name"], format!("app-a-renamed-{suffix}"));
    assert_eq!(
        test.client
            .patch(format!("{}/v1/apps/{app_a}", test.base))
            .bearer_auth(&key_a)
            .json(&json!({"name": "stale", "expected_version": 1}))
            .send()
            .await
            .unwrap()
            .status(),
        409
    );

    // Pagination returns non-overlapping pages.
    for index in 0..3 {
        test.client
            .post(format!("{}/v1/apps", test.base))
            .bearer_auth(&key_a)
            .json(&json!({"name": format!("page-{index}-{suffix}")}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }
    let page1: Value = test
        .client
        .get(format!("{}/v1/apps?limit=2", test.base))
        .bearer_auth(&key_a)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(page1["items"].as_array().unwrap().len(), 2);
    let cursor = page1["next_cursor"].as_str().unwrap();
    let page2: Value = test
        .client
        .get(format!("{}/v1/apps?limit=2&cursor={cursor}", test.base))
        .bearer_auth(&key_a)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids1: Vec<&str> = page1["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect();
    for item in page2["items"].as_array().unwrap() {
        assert!(!ids1.contains(&item["id"].as_str().unwrap()));
    }
    // Tenant B sees none of tenant A's apps.
    let other_apps: Value = test
        .client
        .get(format!("{}/v1/apps", test.base))
        .bearer_auth(&key_b)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(other_apps["items"].as_array().unwrap().len(), 0);

    // Destinations and speaker sources are readable but only admin-granted.
    let destinations: Value = test
        .client
        .get(format!("{}/v1/apps/{app_a}/destinations", test.base))
        .bearer_auth(&key_a)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(destinations["items"], json!(["local"]));
    let sources: Value = test
        .client
        .get(format!("{}/v1/apps/{app_a}/speaker-sources", test.base))
        .bearer_auth(&key_a)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sources["items"], json!(["external"]));
    assert_eq!(
        test.client
            .get(format!("{}/v1/apps/{app_a}/destinations", test.base))
            .bearer_auth(&key_b)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    // Deletion explains what is removed and requires explicit confirmation.
    let impact: Value = test
        .client
        .get(format!("{}/v1/apps/{app_a}/deletion-impact", test.base))
        .bearer_auth(&key_a)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(impact["app_id"], app_a);
    assert!(impact["api_keys"].as_i64().unwrap() >= 2);
    assert!(impact["recordings"].as_i64().unwrap() >= 1);
    assert!(impact["sessions"].as_i64().unwrap() >= 1);
    assert_eq!(impact["destinations"], 1);
    assert_eq!(impact["speaker_sources"], 1);
    assert_eq!(
        test.client
            .get(format!("{}/v1/apps/{app_a}/deletion-impact", test.base))
            .bearer_auth(&key_b)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        test.client
            .delete(format!("{}/v1/apps/{app_a}", test.base))
            .bearer_auth(&key_a)
            .json(&json!({"confirm": "wrong"}))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let deleted: Value = test
        .client
        .delete(format!("{}/v1/apps/{app_a}", test.base))
        .bearer_auth(&key_a)
        .json(&json!({"confirm": app_a}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(deleted["deleted"], true);
    assert_eq!(deleted["impact"]["app_id"], app_a);
    assert_eq!(
        test.client
            .get(format!("{}/v1/apps/{app_a}", test.base))
            .bearer_auth(&key_a)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let app_uuid: uuid::Uuid = app_a.parse().unwrap();
    for (query, binds) in [
        ("SELECT count(*) FROM apps WHERE id = $1", "apps"),
        (
            "SELECT count(*) FROM principals WHERE app_id = $1",
            "principals",
        ),
        (
            "SELECT count(*) FROM api_keys k JOIN principals p ON p.id = k.principal_id WHERE p.app_id = $1",
            "api_keys",
        ),
        (
            "SELECT count(*) FROM app_destinations WHERE app_id = $1",
            "destinations",
        ),
        (
            "SELECT count(*) FROM app_speaker_sources WHERE app_id = $1",
            "speaker_sources",
        ),
    ] {
        let count: i64 = sqlx::query_scalar(query)
            .bind(app_uuid)
            .fetch_one(test.store.pool())
            .await
            .unwrap();
        assert_eq!(count, 0, "{binds} should be removed with app deletion");
    }

    // Management history is tenant-scoped, paginated, and includes every change.
    let history1: Value = test
        .client
        .get(format!("{}/v1/management-history?limit=2", test.base))
        .bearer_auth(&key_a)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(history1["items"].as_array().unwrap().len(), 2);
    let history_cursor = history1["next_cursor"].as_i64().unwrap();
    let history2: Value = test
        .client
        .get(format!(
            "{}/v1/management-history?limit=10&cursor={history_cursor}",
            test.base
        ))
        .bearer_auth(&key_a)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut actions: Vec<String> = history1["items"]
        .as_array()
        .unwrap()
        .iter()
        .chain(history2["items"].as_array().unwrap().iter())
        .filter_map(|item| item["action"].as_str().map(str::to_owned))
        .collect();
    actions.sort();
    for expected in ["app.create", "app.update", "app.delete", "key.create"] {
        assert!(
            actions.iter().any(|action| action == expected),
            "missing audit action {expected}: {actions:?}"
        );
    }
    let history_b: Value = test
        .client
        .get(format!("{}/v1/management-history", test.base))
        .bearer_auth(&key_b)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        history_b["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| { !item["target_id"].as_str().is_some_and(|id| id == app_a) })
    );

    test.cleanup().await;
}

#[tokio::test]
async fn tenant_keys_and_oauth_clients_show_secrets_once_and_are_bounded() {
    let test = setup(424271).await;
    let admin = test.admin_key().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tenant_a = test
        .create_tenant(&admin, &format!("keys-a-{suffix}"))
        .await;
    let tenant_b = test
        .create_tenant(&admin, &format!("keys-b-{suffix}"))
        .await;
    let full_key = test
        .create_tenant_key(&admin, &tenant_a, &all_scope_vec())
        .await;
    let narrow_clients = test
        .create_tenant_key(&admin, &tenant_a, &["clients:manage".into()])
        .await;
    let narrow_apps = test
        .create_tenant_key(&admin, &tenant_a, &["apps:manage".into()])
        .await;
    let other_key = test
        .create_tenant_key(&admin, &tenant_b, &all_scope_vec())
        .await;
    let app_a = test
        .create_admin_app(&admin, &tenant_a, &format!("app-a-{suffix}"))
        .await;
    let app_b = test
        .create_admin_app(&admin, &tenant_b, &format!("app-b-{suffix}"))
        .await;

    // Scopes are bounded by the tenant credential, and tenant scopes are rejected for app keys.
    let forbidden_scope = test
        .client
        .post(format!("{}/v1/apps/{app_a}/keys", test.base))
        .bearer_auth(&narrow_apps)
        .json(&json!({"role": "member", "scopes": ["audio:write"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden_scope.status(), 403);
    let tenant_scope_for_key = test
        .client
        .post(format!("{}/v1/apps/{app_a}/keys", test.base))
        .bearer_auth(&full_key)
        .json(&json!({"role": "member", "scopes": ["apps:manage"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(tenant_scope_for_key.status(), 400);

    // Idempotent key create returns the same one-time secret; stored response is encrypted.
    let created: Value = test
        .client
        .post(format!("{}/v1/apps/{app_a}/keys", test.base))
        .bearer_auth(&full_key)
        .header("idempotency-key", "key-create")
        .json(&json!({"role": "member", "scopes": ["audio:write"]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let key_id = created["id"].as_str().unwrap().to_owned();
    let key_secret = created["key"].as_str().unwrap().to_owned();
    assert!(key_secret.starts_with("sapk_"));
    let replayed: Value = test
        .client
        .post(format!("{}/v1/apps/{app_a}/keys", test.base))
        .bearer_auth(&full_key)
        .header("idempotency-key", "key-create")
        .json(&json!({"role": "member", "scopes": ["audio:write"]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replayed["id"], created["id"]);
    assert_eq!(replayed["key"], created["key"]);
    let tenant_a_uuid: uuid::Uuid = tenant_a.parse().unwrap();
    let stored_bodies: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT response_body FROM tenant_idempotency_records \
         WHERE tenant_id = $1 AND operation = 'tenant.app_key.create' AND key = 'key-create'",
    )
    .bind(tenant_a_uuid)
    .fetch_all(test.store.pool())
    .await
    .unwrap();
    assert_eq!(stored_bodies.len(), 1);
    assert!(
        !stored_bodies[0]
            .windows(key_secret.len())
            .any(|window| window == key_secret.as_bytes()),
        "idempotency record must not store the plaintext key"
    );
    let conflict = test
        .client
        .post(format!("{}/v1/apps/{app_a}/keys", test.base))
        .bearer_auth(&full_key)
        .header("idempotency-key", "key-create")
        .json(&json!({"role": "viewer"}))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), 409);

    // Read/list never return the secret, and pagination works.
    let second_key: Value = test
        .client
        .post(format!("{}/v1/apps/{app_a}/keys", test.base))
        .bearer_auth(&full_key)
        .json(&json!({"role": "viewer"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let key_read: Value = test
        .client
        .get(format!("{}/v1/apps/{app_a}/keys/{key_id}", test.base))
        .bearer_auth(&full_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(key_read.get("key").is_none());
    assert!(key_read.get("secret").is_none());
    let key_list: Value = test
        .client
        .get(format!("{}/v1/apps/{app_a}/keys?limit=1", test.base))
        .bearer_auth(&full_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(key_list["items"].as_array().unwrap().len(), 1);
    assert!(!key_list.to_string().contains(&key_secret));
    let key_list_cursor = key_list["next_cursor"].as_str().unwrap();
    let key_page2: Value = test
        .client
        .get(format!(
            "{}/v1/apps/{app_a}/keys?limit=10&cursor={key_list_cursor}",
            test.base
        ))
        .bearer_auth(&full_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!key_page2.to_string().contains(&key_secret));
    // Cross-tenant key access is missing.
    assert_eq!(
        test.client
            .get(format!("{}/v1/apps/{app_a}/keys/{key_id}", test.base))
            .bearer_auth(&other_key)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        test.client
            .get(format!("{}/v1/apps/{app_b}/keys/{key_id}", test.base))
            .bearer_auth(&full_key)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    // Rotation is bounded by the caller's scopes: narrow apps:manage cannot mint
    // a secret for a key carrying audio:write.
    assert_eq!(
        test.client
            .post(format!(
                "{}/v1/apps/{app_a}/keys/{key_id}/rotate",
                test.base
            ))
            .bearer_auth(&narrow_apps)
            .json(&json!({"overlap_seconds": 0}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    // Rotation shows a new secret once; revocation is scoped and audited.
    let rotated: Value = test
        .client
        .post(format!(
            "{}/v1/apps/{app_a}/keys/{key_id}/rotate",
            test.base
        ))
        .bearer_auth(&full_key)
        .json(&json!({"overlap_seconds": 0}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(rotated["key"], created["key"]);
    let rotated_key_secret = rotated["key"].as_str().unwrap().to_owned();
    let new_key_id = rotated["id"].as_str().unwrap().to_owned();
    let rotated_key_read: Value = test
        .client
        .get(format!("{}/v1/apps/{app_a}/keys/{new_key_id}", test.base))
        .bearer_auth(&narrow_apps)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!rotated_key_read.to_string().contains(&rotated_key_secret));
    assert_eq!(
        test.client
            .delete(format!("{}/v1/apps/{app_a}/keys/{new_key_id}", test.base))
            .bearer_auth(&other_key)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let revoked: Value = test
        .client
        .delete(format!("{}/v1/apps/{app_a}/keys/{new_key_id}", test.base))
        .bearer_auth(&narrow_apps)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(revoked["revoked"], true);
    assert_eq!(
        test.client
            .delete(format!("{}/v1/apps/{app_a}/keys/{new_key_id}", test.base))
            .bearer_auth(&narrow_apps)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let _second_key_id = second_key["id"].as_str().unwrap();

    // OAuth clients use the existing client model and bounded scopes.
    let forbidden_client = test
        .client
        .post(format!("{}/v1/apps/{app_a}/oauth-clients", test.base))
        .bearer_auth(&narrow_clients)
        .json(&json!({
            "name": "forbidden",
            "client_type": "secret",
            "allowed_scopes": ["jobs:read"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden_client.status(), 403);
    let compliance_client = test
        .client
        .post(format!("{}/v1/apps/{app_a}/oauth-clients", test.base))
        .bearer_auth(&full_key)
        .json(&json!({
            "name": "compliance",
            "client_type": "secret",
            "allowed_scopes": ["compliance:override"]
        }))
        .send()
        .await
        .unwrap();
    // full_key carries all scopes, so granting compliance is allowed; narrow_clients was rejected above.
    assert_eq!(compliance_client.status(), 200);
    let compliance_client: Value = compliance_client.json().await.unwrap();
    let compliance_client_id = compliance_client["client"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        test.client
            .delete(format!(
                "{}/v1/apps/{app_a}/oauth-clients/{compliance_client_id}",
                test.base
            ))
            .bearer_auth(&full_key)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    // A tenant key without compliance:override cannot grant it.
    let no_compliance = test
        .create_tenant_key(&admin, &tenant_a, &["clients:manage".into()])
        .await;
    let denied_compliance = test
        .client
        .post(format!("{}/v1/apps/{app_a}/oauth-clients", test.base))
        .bearer_auth(&no_compliance)
        .json(&json!({
            "name": "denied",
            "client_type": "secret",
            "allowed_scopes": ["compliance:override"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(denied_compliance.status(), 403);

    let created_client: Value = test
        .client
        .post(format!("{}/v1/apps/{app_a}/oauth-clients", test.base))
        .bearer_auth(&full_key)
        .header("idempotency-key", "client-create")
        .json(&json!({
            "name": "secret-client",
            "client_type": "secret",
            "allowed_scopes": ["jobs:read"]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let client_id = created_client["client"]["id"].as_str().unwrap().to_owned();
    let client_secret = created_client["secret"].as_str().unwrap().to_owned();
    assert!(client_secret.starts_with("sapcs_"));
    let replay_client: Value = test
        .client
        .post(format!("{}/v1/apps/{app_a}/oauth-clients", test.base))
        .bearer_auth(&full_key)
        .header("idempotency-key", "client-create")
        .json(&json!({
            "name": "secret-client",
            "client_type": "secret",
            "allowed_scopes": ["jobs:read"]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        replay_client["client"]["id"],
        created_client["client"]["id"]
    );
    assert_eq!(replay_client["secret"], created_client["secret"]);
    let second_client: Value = test
        .client
        .post(format!("{}/v1/apps/{app_a}/oauth-clients", test.base))
        .bearer_auth(&full_key)
        .json(&json!({
            "name": "second-client",
            "client_type": "secret",
            "allowed_scopes": ["jobs:read"]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(second_client["secret"].is_string());

    let client_read: Value = test
        .client
        .get(format!(
            "{}/v1/apps/{app_a}/oauth-clients/{client_id}",
            test.base
        ))
        .bearer_auth(&full_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(client_read.get("secret").is_none());
    assert!(!client_read.to_string().contains(&client_secret));
    let client_list: Value = test
        .client
        .get(format!(
            "{}/v1/apps/{app_a}/oauth-clients?limit=1",
            test.base
        ))
        .bearer_auth(&full_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(client_list["items"].as_array().unwrap().len(), 1);
    assert!(!client_list.to_string().contains(&client_secret));
    assert_eq!(
        test.client
            .get(format!(
                "{}/v1/apps/{app_a}/oauth-clients/{client_id}",
                test.base
            ))
            .bearer_auth(&other_key)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        test.client
            .get(format!(
                "{}/v1/apps/{app_b}/oauth-clients/{client_id}",
                test.base
            ))
            .bearer_auth(&full_key)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let rotated_client: Value = test
        .client
        .post(format!(
            "{}/v1/apps/{app_a}/oauth-clients/{client_id}/rotate",
            test.base
        ))
        .bearer_auth(&full_key)
        .json(&json!({"overlap_seconds": 0}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        rotated_client["secret"]
            .as_str()
            .unwrap()
            .starts_with("sapcs_")
    );
    assert_ne!(rotated_client["secret"], created_client["secret"]);
    let rotated_client_secret = rotated_client["secret"].as_str().unwrap().to_owned();
    let rotated_client_read: Value = test
        .client
        .get(format!(
            "{}/v1/apps/{app_a}/oauth-clients/{client_id}",
            test.base
        ))
        .bearer_auth(&full_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !rotated_client_read
            .to_string()
            .contains(&rotated_client_secret)
    );
    assert!(rotated_client_read.get("secret").is_none());
    assert_eq!(
        test.client
            .delete(format!(
                "{}/v1/apps/{app_a}/oauth-clients/{client_id}",
                test.base
            ))
            .bearer_auth(&other_key)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let revoked_client: Value = test
        .client
        .delete(format!(
            "{}/v1/apps/{app_a}/oauth-clients/{client_id}",
            test.base
        ))
        .bearer_auth(&full_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(revoked_client["revoked"], true);

    // OAuth access tokens are app credentials and cannot use tenant routes.
    let token_body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("grant_type", "client_credentials"),
            ("client_id", second_client["client"]["id"].as_str().unwrap()),
            ("client_secret", second_client["secret"].as_str().unwrap()),
        ])
        .finish();
    let token: Value = test
        .client
        .post(format!("{}/oauth/token", test.base))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(token_body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let access_token = token["access_token"].as_str().unwrap();
    assert_eq!(
        test.client
            .get(format!("{}/v1/apps", test.base))
            .bearer_auth(access_token)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );

    test.cleanup().await;
}

#[tokio::test]
async fn tenant_limits_usage_bounds_and_conflict_detection() {
    let test = setup(424272).await;
    let admin = test.admin_key().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tenant_a = test
        .create_tenant(&admin, &format!("limits-a-{suffix}"))
        .await;
    let tenant_b = test
        .create_tenant(&admin, &format!("limits-b-{suffix}"))
        .await;
    let scopes = all_scope_vec();
    let key_a = test.create_tenant_key(&admin, &tenant_a, &scopes).await;
    let key_b = test.create_tenant_key(&admin, &tenant_b, &scopes).await;
    let usage_only = test
        .create_tenant_key(&admin, &tenant_a, &["usage:read".into()])
        .await;
    let limits_only = test
        .create_tenant_key(&admin, &tenant_a, &["limits:manage".into()])
        .await;
    let app_a = test
        .create_admin_app(&admin, &tenant_a, &format!("app-a-{suffix}"))
        .await;
    let app_b = test
        .create_admin_app(&admin, &tenant_b, &format!("app-b-{suffix}"))
        .await;

    // Tenant limits include seeded dimensions and current use.
    let limits: Value = test
        .client
        .get(format!("{}/v1/limits", test.base))
        .bearer_auth(&usage_only)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let tenant_limits = limits["tenant"].as_array().unwrap();
    assert!(
        tenant_limits
            .iter()
            .any(|item| { item["dimension"] == "concurrent_jobs" && item["limit_value"] == 64 })
    );
    assert!(tenant_limits.iter().any(|item| {
        item["dimension"] == "requests_per_minute" && item["used"].is_i64() && item["reserved"] == 0
    }));
    // Limits update requires limits:manage.
    assert_eq!(
        test.client
            .put(format!("{}/v1/apps/{app_a}/limits", test.base))
            .bearer_auth(&usage_only)
            .json(&json!({
                "dimension": "concurrent_jobs",
                "limit_value": 2
            }))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    // Lowering within bound succeeds; reading requires usage:read.
    let set: Value = test
        .client
        .put(format!("{}/v1/apps/{app_a}/limits", test.base))
        .bearer_auth(&limits_only)
        .json(&json!({
            "dimension": "concurrent_jobs",
            "limit_value": 2
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(set["limit_value"], 2);
    assert_eq!(set["scope_kind"], "app");
    let with_app: Value = test
        .client
        .get(format!("{}/v1/limits?app_id={app_a}", test.base))
        .bearer_auth(&usage_only)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        with_app["app"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| { item["dimension"] == "concurrent_jobs" && item["limit_value"] == 2 })
    );
    // User limits use app-local user_ref scope ids.
    let set_user: Value = test
        .client
        .put(format!("{}/v1/apps/{app_a}/limits", test.base))
        .bearer_auth(&limits_only)
        .json(&json!({
            "user_ref": "alice",
            "dimension": "concurrent_jobs",
            "limit_value": 1
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(set_user["scope_kind"], "user");
    assert_eq!(set_user["scope_id"], format!("{app_a}:alice"));
    let with_user: Value = test
        .client
        .get(format!(
            "{}/v1/limits?app_id={app_a}&user_ref=alice",
            test.base
        ))
        .bearer_auth(&usage_only)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        with_user["user"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| { item["dimension"] == "concurrent_jobs" && item["limit_value"] == 1 })
    );

    // Conditional update conflicts and never exceeds the tenant bound.
    let conflict = test
        .client
        .put(format!("{}/v1/apps/{app_a}/limits", test.base))
        .bearer_auth(&limits_only)
        .json(&json!({
            "dimension": "concurrent_jobs",
            "limit_value": 2,
            "expected_limit_value": 1
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), 409);
    let above_bound = test
        .client
        .put(format!("{}/v1/apps/{app_a}/limits", test.base))
        .bearer_auth(&limits_only)
        .json(&json!({
            "dimension": "concurrent_jobs",
            "limit_value": 65
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(above_bound.status(), 400);
    let unlimited_above_bound = test
        .client
        .put(format!("{}/v1/apps/{app_a}/limits", test.base))
        .bearer_auth(&limits_only)
        .json(&json!({
            "dimension": "concurrent_jobs",
            "limit_value": -1
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(unlimited_above_bound.status(), 400);
    let lowered: Value = test
        .client
        .put(format!("{}/v1/apps/{app_a}/limits", test.base))
        .bearer_auth(&limits_only)
        .json(&json!({
            "dimension": "concurrent_jobs",
            "limit_value": 1,
            "expected_limit_value": 2
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(lowered["limit_value"], 1);
    assert_eq!(lowered["previous_limit_value"], 2);

    // Cross-tenant limit routes behave as missing.
    assert_eq!(
        test.client
            .get(format!("{}/v1/limits?app_id={app_a}", test.base))
            .bearer_auth(&key_b)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        test.client
            .put(format!("{}/v1/apps/{app_a}/limits", test.base))
            .bearer_auth(&key_b)
            .json(&json!({
                "dimension": "concurrent_jobs",
                "limit_value": 1
            }))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        test.client
            .put(format!("{}/v1/apps/{app_b}/limits", test.base))
            .bearer_auth(&key_a)
            .json(&json!({
                "dimension": "concurrent_jobs",
                "limit_value": 1
            }))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    // Invalid app/user combinations and dimensions are rejected.
    assert_eq!(
        test.client
            .get(format!("{}/v1/limits?user_ref=alice", test.base))
            .bearer_auth(&usage_only)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        test.client
            .put(format!("{}/v1/apps/{app_a}/limits", test.base))
            .bearer_auth(&limits_only)
            .json(&json!({"dimension": "unknown", "limit_value": 1}))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );

    test.cleanup().await;
}
