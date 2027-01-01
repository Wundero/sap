use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, all_scopes};
use sap_server::oauth::{ClientMetadataFetcher, JwksFetcher, OAuthConfig};
use sap_store::Store;
use serde_json::{Value, json};

const MODULUS: &str = "uyaJ1X1sXjdgtzm-sDyzOZXb2K0gvTnMQwicXlFV_fT6AGEGKew7W0StZFCTInLBgOQB8MevN16rtV2YIZRb2V7QSl6MOzVnGAzL6WNe6KiDSjZ67NkTYyy4kCkinRzniIX8zDjn9GgXXSvCx54E3pRRphRk5eGsm0CdCl35-iSZEsIaTrBd0lGnCyiun-cBEzaliSLymXRDlaqqH3SSuM1uRxr8XRsDWXPZ9RuI6Jvb88jH2w30nAnC5C-A_lwJ8e8dbMJ0H2rLudrMuLCGZ7GFw4gsu7riCU6wksa9XpW7Z5-JDZqHv50HiCH_FWw68znUt9B5HSZFdI6MLgJ67Q";

fn public_jwk(kid: &str) -> Value {
    json!({
        "kty": "RSA",
        "kid": kid,
        "use": "sig",
        "alg": "RS256",
        "n": MODULUS,
        "e": "AQAB"
    })
}

struct MockFetcher {
    set: JwkSet,
}

#[async_trait::async_trait]
impl JwksFetcher for MockFetcher {
    async fn fetch_jwks(&self, _url: &str) -> Result<JwkSet, String> {
        Ok(self.set.clone())
    }
}

struct MockMetadataFetcher {
    documents: HashMap<String, Value>,
}

#[async_trait::async_trait]
impl ClientMetadataFetcher for MockMetadataFetcher {
    async fn fetch_metadata(&self, url: &str) -> Result<Value, String> {
        self.documents
            .get(url)
            .cloned()
            .ok_or_else(|| "metadata not found".to_owned())
    }
}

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

    async fn create_app(&self, admin: &str, tenant_id: &str, name: &str) -> String {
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

    async fn create_registration_token(&self, key: &str, app_id: &str, body: Value) -> Value {
        self.client
            .post(format!(
                "{}/v1/apps/{app_id}/registration-tokens",
                self.base
            ))
            .bearer_auth(key)
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn register(&self, token: &str, body: Value) -> reqwest::Response {
        self.client
            .post(format!("{}/oauth/register", self.base))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    async fn token_form(
        &self,
        basic: Option<(&str, &str)>,
        form: &[(&str, &str)],
    ) -> reqwest::Response {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(form)
            .finish();
        let mut request = self
            .client
            .post(format!("{}/oauth/token", self.base))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body);
        if let Some((client_id, secret)) = basic {
            request = request.basic_auth(client_id, Some(secret));
        }
        request.send().await.unwrap()
    }

    async fn access_token(
        &self,
        client_id: &str,
        secret: &str,
        scope: Option<&str>,
    ) -> reqwest::Response {
        let mut form = vec![("grant_type", "client_credentials")];
        if let Some(scope) = scope {
            form.push(("scope", scope));
        }
        self.token_form(Some((client_id, secret)), &form).await
    }

    async fn cleanup(self) {
        self.server.abort();
        let _ = tokio::fs::remove_dir_all(self.root).await;
    }
}

fn test_oauth_config() -> OAuthConfig {
    OAuthConfig {
        issuer: "https://sap.test".into(),
        jwks_cache_ttl: std::time::Duration::from_secs(60),
        ..OAuthConfig::default()
    }
}

async fn setup_with(
    lock_id: i64,
    config: OAuthConfig,
    documents: HashMap<String, Value>,
) -> TestServer {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(lock_id)
        .execute(&mut *db_lock)
        .await
        .unwrap();
    sqlx::query("DELETE FROM auth_failure_counters WHERE key LIKE 'oauth%'")
        .execute(&mut *db_lock)
        .await
        .unwrap();
    let set_keys =
        vec![serde_json::from_value::<jsonwebtoken::jwk::Jwk>(public_jwk("test-key")).unwrap()];
    let fetcher = MockFetcher {
        set: JwkSet { keys: set_keys },
    };
    let root = std::env::temp_dir().join(format!("sap-oauth-reg-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let auth = AuthService::new(store.clone(), AuthMode::Required)
        .with_oauth_config(config)
        .with_jwks_fetcher(Arc::new(fetcher))
        .with_metadata_fetcher(Arc::new(MockMetadataFetcher { documents }));
    let state = api::AppState {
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

async fn setup() -> TestServer {
    setup_with(424263, test_oauth_config(), HashMap::new()).await
}

fn all_scope_vec() -> Vec<String> {
    let mut scopes: Vec<String> = all_scopes().into_iter().collect();
    scopes.sort();
    scopes
}

async fn register_app(test: &TestServer) -> (String, String, String, String) {
    let admin = test.admin_key().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tenant = test
        .create_tenant(&admin, &format!("reg-tenant-{suffix}"))
        .await;
    let key = test
        .create_tenant_key(&admin, &tenant, &all_scope_vec())
        .await;
    let app = test
        .create_app(&admin, &tenant, &format!("reg-app-{suffix}"))
        .await;
    (tenant, key, app, admin)
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn assertion(claims: Value, kid: &str) -> String {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(kid.into());
    jsonwebtoken::encode(
        &header,
        &claims,
        &EncodingKey::from_rsa_pem(include_bytes!("fixtures/oidc-test-key.pem")).unwrap(),
    )
    .unwrap()
}

async fn assertion_token(
    test: &TestServer,
    client_id: &str,
    assertion_value: &str,
) -> reqwest::Response {
    test.token_form(
        None,
        &[
            ("grant_type", "client_credentials"),
            ("client_id", client_id),
            (
                "client_assertion_type",
                "urn:ietf:params:oauth:client-assertion-type:jwt-bearer",
            ),
            ("client_assertion", assertion_value),
        ],
    )
    .await
}

#[tokio::test]
async fn registration_tokens_are_bounded_listed_revoked_and_isolated() {
    let test = setup().await;
    let (tenant_a, key_a, app_a, admin) = register_app(&test).await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tenant_b = test
        .create_tenant(&admin, &format!("reg-tenant-b-{suffix}"))
        .await;
    let key_b = test
        .create_tenant_key(&admin, &tenant_b, &all_scope_vec())
        .await;

    let narrow = test
        .create_tenant_key(&admin, &tenant_a, &["clients:manage".into()])
        .await;
    let denied = test
        .client
        .post(format!("{}/v1/apps/{app_a}/registration-tokens", test.base))
        .bearer_auth(&narrow)
        .json(&json!({
            "allowed_scopes": ["jobs:read"],
            "allowed_client_types": ["secret"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);

    let created = test
        .create_registration_token(
            &key_a,
            &app_a,
            json!({
                "name": "automation",
                "allowed_scopes": ["jobs:read", "live:use"],
                "allowed_client_types": ["secret", "private_key_jwt"],
                "expires_at": "2027-12-01T00:00:00Z",
                "max_uses": 2
            }),
        )
        .await;
    let raw = created["registration_token"].as_str().unwrap().to_owned();
    assert!(raw.starts_with("saprt_"));
    let token_id = created["token"]["id"].as_str().unwrap().to_owned();
    assert_eq!(created["token"]["max_uses"], 2);
    assert_eq!(created["token"]["uses_count"], 0);
    assert_eq!(
        created["token"]["allowed_scopes"],
        json!(["jobs:read", "live:use"])
    );

    let listed: Value = test
        .client
        .get(format!("{}/v1/apps/{app_a}/registration-tokens", test.base))
        .bearer_auth(&key_a)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
    assert_eq!(listed["items"][0]["id"], token_id);
    assert!(listed["items"][0].get("registration_token").is_none());

    // Another tenant cannot read, list, or revoke this app's token.
    for response in [
        test.client
            .get(format!("{}/v1/apps/{app_a}/registration-tokens", test.base))
            .bearer_auth(&key_b)
            .send()
            .await
            .unwrap(),
        test.client
            .get(format!(
                "{}/v1/apps/{app_a}/registration-tokens/{token_id}",
                test.base
            ))
            .bearer_auth(&key_b)
            .send()
            .await
            .unwrap(),
        test.client
            .delete(format!(
                "{}/v1/apps/{app_a}/registration-tokens/{token_id}",
                test.base
            ))
            .bearer_auth(&key_b)
            .send()
            .await
            .unwrap(),
    ] {
        assert_eq!(response.status(), 404);
    }

    let first = test
        .register(
            &raw,
            json!({
                "client_name": "first",
                "client_type": "secret",
                "scope": "jobs:read"
            }),
        )
        .await;
    assert_eq!(first.status(), 201);
    let first: Value = first.json().await.unwrap();
    let client_id = first["client_id"].as_str().unwrap().to_owned();
    let secret = first["client_secret"].as_str().unwrap().to_owned();
    assert!(
        first["registration_access_token"]
            .as_str()
            .unwrap()
            .starts_with("sapra_")
    );

    let second = test
        .register(
            &raw,
            json!({
                "client_name": "second",
                "client_type": "secret",
                "scope": "jobs:read"
            }),
        )
        .await;
    assert_eq!(second.status(), 201);

    // Use limit is exhausted.
    let third = test
        .register(
            &raw,
            json!({
                "client_name": "third",
                "client_type": "secret",
                "scope": "jobs:read"
            }),
        )
        .await;
    assert_eq!(third.status(), 401);
    let third: Value = third.json().await.unwrap();
    assert_eq!(third["error"], "invalid_token");

    // Revoking with revoke_clients revokes clients created with the token.
    let revoked: Value = test
        .client
        .delete(format!(
            "{}/v1/apps/{app_a}/registration-tokens/{token_id}?revoke_clients=true",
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
    assert_eq!(revoked["revoked"], true);
    assert_eq!(revoked["clients_revoked"], 2);
    let token_response = test.access_token(&client_id, &secret, None).await;
    assert_eq!(token_response.status(), 401);

    // Every registration audit row records the allowing token.
    let events = test
        .store
        .list_tenant_audit(sap_domain::TenantId(tenant_a.parse().unwrap()), 100, None)
        .await
        .unwrap();
    let register_events: Vec<_> = events
        .iter()
        .filter(|event| event.action == "oauth_client.register")
        .collect();
    assert_eq!(register_events.len(), 2);
    for event in register_events {
        assert_eq!(event.details["after"]["registration_token_id"], token_id);
        assert_eq!(event.details["after"]["registration_source"], "rfc7591");
    }
}

#[tokio::test]
async fn rfc7591_and_rfc7592_round_trip_bounds_unknown_fields_and_token_types() {
    let test = setup().await;
    let (_, key, app, _) = register_app(&test).await;
    let token = test
        .create_registration_token(
            &key,
            &app,
            json!({
                "allowed_scopes": ["jobs:read", "live:use"],
                "allowed_client_types": ["secret", "private_key_jwt", "workload"],
                "expires_at": "2027-12-01T00:00:00Z",
                "max_uses": 10
            }),
        )
        .await;
    let raw = token["registration_token"].as_str().unwrap();

    // Unknown metadata is ignored and the response shows what was registered.
    let registered = test
        .register(
            raw,
            json!({
                "client_name": "secret-client",
                "token_endpoint_auth_method": "client_secret_basic",
                "grant_types": ["client_credentials"],
                "response_types": [],
                "redirect_uris": ["https://ignored.example/callback"],
                "scope": "jobs:read",
                "unknown_field": {"ignored": true}
            }),
        )
        .await;
    assert_eq!(registered.status(), 201);
    let registered: Value = registered.json().await.unwrap();
    assert_eq!(registered["scope"], "jobs:read");
    assert_eq!(registered["grant_types"], json!(["client_credentials"]));
    assert_eq!(registered["response_types"], json!([]));
    assert_eq!(registered["redirect_uris"], json!([]));
    assert!(registered.get("unknown_field").is_none());
    let client_id = registered["client_id"].as_str().unwrap().to_owned();
    let secret = registered["client_secret"].as_str().unwrap().to_owned();
    let access_token = registered["registration_access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let client_uri = registered["registration_client_uri"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(client_uri.ends_with(&format!("/oauth/register/{client_id}")));

    // Scope and client type cannot exceed the registration token.
    let over_scope = test
        .register(
            raw,
            json!({"client_type": "secret", "scope": "audio:write"}),
        )
        .await;
    assert_eq!(over_scope.status(), 400);
    let over_scope: Value = over_scope.json().await.unwrap();
    assert_eq!(over_scope["error"], "invalid_client_metadata");

    let over_type = test
        .register(
            raw,
            json!({
                "client_type": "workload",
                "jwks_uri": "https://keys.example/jwks",
                "workload_issuer": "https://issuer.example",
                "workload_audience": "sap",
                "workload_subject_patterns": ["repo:octo-org/octo-repo:*"],
                "allowed_algorithms": ["RS256"]
            }),
        )
        .await;
    assert_eq!(over_type.status(), 201);
    let workload: Value = over_type.json().await.unwrap();
    let workload_id = workload["client_id"].as_str().unwrap();
    let workload_assertion = assertion(
        json!({
            "iss": "https://issuer.example",
            "sub": "repo:octo-org/octo-repo:main",
            "aud": "sap",
            "exp": unix_now() + 60,
            "iat": unix_now(),
            "jti": uuid::Uuid::new_v4().to_string(),
        }),
        "test-key",
    );
    let workload_token = assertion_token(&test, workload_id, &workload_assertion).await;
    assert_eq!(workload_token.status(), 200);
    let workload_token: Value = workload_token.json().await.unwrap();
    assert_eq!(workload_token["scope"], "jobs:read live:use");

    // Private key JWT works through RFC 7591 with a JWKS URL.
    let key_client = test
        .register(
            raw,
            json!({
                "client_name": "signing-client",
                "token_endpoint_auth_method": "private_key_jwt",
                "jwks_uri": "https://keys.example/jwks",
                "allowed_algorithms": ["RS256"],
                "scope": "jobs:read live:use"
            }),
        )
        .await;
    assert_eq!(key_client.status(), 201);
    let key_client: Value = key_client.json().await.unwrap();
    assert_eq!(key_client["client_secret"], Value::Null);
    let key_client_id = key_client["client_id"].as_str().unwrap();
    let key_assertion = assertion(
        json!({
            "iss": key_client_id,
            "sub": key_client_id,
            "aud": "https://sap.test",
            "exp": unix_now() + 60,
            "iat": unix_now(),
            "jti": uuid::Uuid::new_v4().to_string(),
        }),
        "test-key",
    );
    let key_token = assertion_token(&test, key_client_id, &key_assertion).await;
    assert_eq!(key_token.status(), 200);

    // Secret client token works and respects registered scopes.
    let token_response = test
        .access_token(&client_id, &secret, Some("jobs:read"))
        .await;
    assert_eq!(token_response.status(), 200);
    let token_response: Value = token_response.json().await.unwrap();
    assert_eq!(token_response["scope"], "jobs:read");
    let denied_scope = test
        .access_token(&client_id, &secret, Some("live:use"))
        .await;
    assert_eq!(denied_scope.status(), 400);
    let denied_scope: Value = denied_scope.json().await.unwrap();
    assert_eq!(denied_scope["error"], "invalid_scope");

    // RFC 7592 read.
    let read: Value = test
        .client
        .get(format!("{}/oauth/register/{client_id}", test.base))
        .bearer_auth(&access_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(read["client_name"], "secret-client");
    assert_eq!(read["scope"], "jobs:read");

    // RFC 7592 update narrows metadata and max clients still cannot exceed token scope.
    let updated = test
        .client
        .put(format!("{}/oauth/register/{client_id}", test.base))
        .bearer_auth(&access_token)
        .json(&json!({
            "client_name": "renamed",
            "token_endpoint_auth_method": "client_secret_post",
            "scope": "live:use",
            "unknown_metadata": "ignored"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(updated.status(), 200);
    let updated: Value = updated.json().await.unwrap();
    assert_eq!(updated["client_name"], "renamed");
    assert_eq!(updated["scope"], "live:use");
    let widened = test
        .client
        .put(format!("{}/oauth/register/{client_id}", test.base))
        .bearer_auth(&access_token)
        .json(&json!({
            "client_name": "renamed",
            "scope": "audio:write"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(widened.status(), 400);

    // RFC 7592 delete revokes the client and its tokens.
    let deleted = test
        .client
        .delete(format!("{}/oauth/register/{client_id}", test.base))
        .bearer_auth(&access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), 204);
    let after_delete = test
        .client
        .get(format!("{}/oauth/register/{client_id}", test.base))
        .bearer_auth(&access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(after_delete.status(), 401);
    let token_after_delete = test.access_token(&client_id, &secret, None).await;
    assert_eq!(token_after_delete.status(), 401);
}

#[tokio::test]
async fn browser_redirect_and_unsupported_grants_are_refused() {
    let test = setup().await;
    let (_, key, app, _) = register_app(&test).await;
    let token = test
        .create_registration_token(
            &key,
            &app,
            json!({
                "allowed_scopes": ["jobs:read"],
                "allowed_client_types": ["secret"],
                "expires_at": "2027-12-01T00:00:00Z"
            }),
        )
        .await;
    let raw = token["registration_token"].as_str().unwrap();

    let authorize = test
        .client
        .get(format!(
            "{}/oauth/authorize?response_type=code&client_id=x&redirect_uri=https://example.com/cb",
            test.base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(authorize.status(), 400);
    let authorize: Value = authorize.json().await.unwrap();
    assert_eq!(authorize["error"], "unsupported_response_type");

    for grant in ["authorization_code", "refresh_token"] {
        let response = test
            .token_form(None, &[("grant_type", grant), ("client_id", "x")])
            .await;
        assert_eq!(response.status(), 400);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["error"], "unsupported_grant_type");
        assert!(
            body["error_description"]
                .as_str()
                .unwrap()
                .contains("not supported")
        );
    }

    let auth_code = test
        .register(
            raw,
            json!({
                "client_name": "browser",
                "grant_types": ["authorization_code"],
                "response_types": ["code"],
                "redirect_uris": ["https://example.com/cb"]
            }),
        )
        .await;
    assert_eq!(auth_code.status(), 400);
    let auth_code: Value = auth_code.json().await.unwrap();
    assert_eq!(auth_code["error"], "invalid_client_metadata");

    let response_type = test
        .register(
            raw,
            json!({
                "client_name": "browser",
                "response_types": ["code"]
            }),
        )
        .await;
    assert_eq!(response_type.status(), 400);
    let response_type: Value = response_type.json().await.unwrap();
    assert_eq!(response_type["error"], "invalid_client_metadata");
}

#[tokio::test]
async fn client_metadata_documents_are_opt_in_bounded_and_ignore_unknown_fields() {
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let url = format!("https://client.example/{suffix}/metadata.json");
    let public_url = format!("https://client.example/{suffix}/public.json");
    let document = json!({
        "client_id": url,
        "client_name": "metadata-client",
        "token_endpoint_auth_method": "private_key_jwt",
        "grant_types": ["client_credentials"],
        "response_types": [],
        "scope": "jobs:read live:use unknown:scope",
        "jwks": {"keys": [public_jwk("test-key")]},
        "unknown_metadata": "ignored"
    });
    let documents = HashMap::from([
        (url.clone(), document),
        (
            public_url.clone(),
            json!({
                "client_id": public_url,
                "client_name": "public-client",
                "token_endpoint_auth_method": "client_secret_basic",
                "grant_types": ["client_credentials"]
            }),
        ),
    ]);

    let disabled = setup().await;
    let (_, key, app, _) = register_app(&disabled).await;
    let disabled_response = disabled
        .client
        .post(format!(
            "{}/v1/apps/{app}/oauth-client-metadata",
            disabled.base
        ))
        .bearer_auth(&key)
        .json(&json!({
            "url": url,
            "allowed_scopes": ["jobs:read"],
            "allowed_client_types": ["private_key_jwt"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(disabled_response.status(), 400);
    disabled.cleanup().await;

    let mut config = test_oauth_config();
    config.client_metadata_enabled = true;
    let test = setup_with(424264, config, documents).await;
    let (_, key, app, _) = register_app(&test).await;

    let approved = test
        .client
        .post(format!("{}/v1/apps/{app}/oauth-client-metadata", test.base))
        .bearer_auth(&key)
        .json(&json!({
            "url": url,
            "allowed_scopes": ["jobs:read"],
            "allowed_client_types": ["private_key_jwt"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(approved.status(), 200);
    let approved: Value = approved.json().await.unwrap();
    assert_eq!(approved["client_type"], "private_key_jwt");
    assert_eq!(approved["allowed_scopes"], json!(["jobs:read"]));
    assert_eq!(approved["metadata_document_url"], url);
    assert_eq!(approved["registration_source"], "metadata_document");
    assert!(approved.get("secret").is_none());
    assert!(approved.get("unknown_metadata").is_none());

    let assertion_value = assertion(
        json!({
            "iss": url,
            "sub": url,
            "aud": "https://sap.test",
            "exp": unix_now() + 60,
            "iat": unix_now(),
            "jti": uuid::Uuid::new_v4().to_string(),
        }),
        "test-key",
    );
    let token_response = assertion_token(&test, &url, &assertion_value).await;
    assert_eq!(token_response.status(), 200);
    let token_response: Value = token_response.json().await.unwrap();
    assert_eq!(token_response["scope"], "jobs:read");

    // Metadata clients cannot use a shared secret.
    let shared_secret = test
        .client
        .post(format!("{}/v1/apps/{app}/oauth-client-metadata", test.base))
        .bearer_auth(&key)
        .json(&json!({
            "url": public_url,
            "allowed_scopes": ["jobs:read"],
            "allowed_client_types": ["secret"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(shared_secret.status(), 400);

    // Disallowed client type is rejected before registration.
    let disallowed_type = test
        .client
        .post(format!("{}/v1/apps/{app}/oauth-client-metadata", test.base))
        .bearer_auth(&key)
        .json(&json!({
            "url": url,
            "allowed_scopes": ["jobs:read"],
            "allowed_client_types": ["workload"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(disallowed_type.status(), 400);
}

#[tokio::test]
async fn limits_expiry_and_audit_for_dynamic_clients() {
    let mut config = test_oauth_config();
    config.max_clients_per_app = 1;
    config.registrations_per_minute = 100;
    config.unused_client_ttl_seconds = 60;
    let test = setup_with(424265, config, HashMap::new()).await;
    let (tenant, key, app, _) = register_app(&test).await;
    let token = test
        .create_registration_token(
            &key,
            &app,
            json!({
                "allowed_scopes": ["jobs:read"],
                "allowed_client_types": ["secret"],
                "expires_at": "2027-12-01T00:00:00Z",
                "max_uses": 5
            }),
        )
        .await;
    let raw = token["registration_token"].as_str().unwrap();
    let first = test
        .register(raw, json!({"client_name": "one", "scope": "jobs:read"}))
        .await;
    assert_eq!(first.status(), 201);
    let first: Value = first.json().await.unwrap();
    let client_id = first["client_id"].as_str().unwrap().to_owned();
    let details: Value = test
        .client
        .get(format!(
            "{}/v1/apps/{app}/oauth-clients/{client_id}",
            test.base
        ))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(details["registration_source"], "rfc7591");
    assert_eq!(details["registration_token_id"], token["token"]["id"]);
    assert!(details["expires_at"].as_str().is_some());

    let capped = test
        .register(raw, json!({"client_name": "two", "scope": "jobs:read"}))
        .await;
    assert_eq!(capped.status(), 429);
    let capped: Value = capped.json().await.unwrap();
    assert_eq!(capped["error"], "temporarily_unavailable");
    assert!(
        capped["error_description"]
            .as_str()
            .unwrap()
            .contains("maximum OAuth clients")
    );

    // Expired unused clients are rejected immediately and revoked by cleanup.
    sqlx::query("UPDATE oauth_clients SET expires_at = now() - interval '1 second' WHERE id = $1")
        .bind(client_id.parse::<uuid::Uuid>().unwrap())
        .execute(test.store.pool())
        .await
        .unwrap();
    let secret = first["client_secret"].as_str().unwrap();
    let expired_token = test.access_token(&client_id, secret, None).await;
    assert_eq!(expired_token.status(), 401);
    test.store.prune_expired_oauth_state().await.unwrap();
    let record = test
        .store
        .get_oauth_client(sap_domain::OAuthClientId(client_id.parse().unwrap()))
        .await
        .unwrap()
        .unwrap();
    assert!(record.revoked_at.is_some());
    let events = test
        .store
        .list_tenant_audit(sap_domain::TenantId(tenant.parse().unwrap()), 100, None)
        .await
        .unwrap();
    assert!(events.iter().any(|event| {
        event.action == "oauth_client.register"
            && event.details["after"]["registration_token_id"] == token["token"]["id"]
    }));

    // Registration rate limit is separate from the active-client cap.
    let mut rate_config = test_oauth_config();
    rate_config.max_clients_per_app = 100;
    rate_config.registrations_per_minute = 1;
    let rate_test = setup_with(424266, rate_config, HashMap::new()).await;
    let (_, rate_key, rate_app, _) = register_app(&rate_test).await;
    let rate_token = rate_test
        .create_registration_token(
            &rate_key,
            &rate_app,
            json!({
                "allowed_scopes": ["jobs:read"],
                "allowed_client_types": ["secret"],
                "expires_at": "2027-12-01T00:00:00Z",
                "max_uses": 5
            }),
        )
        .await;
    let rate_raw = rate_token["registration_token"].as_str().unwrap();
    let one = rate_test
        .register(rate_raw, json!({"client_name": "one"}))
        .await;
    assert_eq!(one.status(), 201);
    let two = rate_test
        .register(rate_raw, json!({"client_name": "two"}))
        .await;
    assert_eq!(two.status(), 429);
    let two: Value = two.json().await.unwrap();
    assert!(
        two["error_description"]
            .as_str()
            .unwrap()
            .contains("rate limit")
    );
}
