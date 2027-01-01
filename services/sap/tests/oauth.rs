use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, KeyInit, Mac};
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, all_scopes, hash_credential};
use sap_server::oauth::{
    AWS_STS_GET_CALLER_IDENTITY_BODY, CLIENT_ASSERTION_TYPE_AWS_STS, JwksFetcher, OAuthConfig,
};
use sap_store::Store;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wiremock::matchers::{body_string, header, header_regex, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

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

struct TestServer {
    store: Store,
    client: reqwest::Client,
    base: String,
    aws_sts: MockServer,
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
            .json(&json!({"name": name}))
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
        let key: Value = self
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
        (app_id, key["key"].as_str().unwrap().to_owned())
    }

    async fn create_client(&self, admin: &str, body: Value) -> Value {
        self.client
            .post(format!("{}/v1/admin/oauth-clients", self.base))
            .bearer_auth(admin)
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

    async fn access_token(&self, client_id: &str, secret: &str) -> String {
        let response = self
            .token_form(
                Some((client_id, secret)),
                &[("grant_type", "client_credentials")],
            )
            .await;
        let status = response.status();
        let body: Value = response.json().await.unwrap();
        assert_eq!(status, 200, "token response failed: {body}");
        body["access_token"].as_str().unwrap().to_owned()
    }

    async fn cleanup(self) {
        self.server.abort();
        let _ = tokio::fs::remove_dir_all(self.root).await;
    }
}

async fn setup() -> TestServer {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424262)")
        .execute(&mut *db_lock)
        .await
        .unwrap();
    sqlx::query("DELETE FROM auth_failure_counters WHERE key LIKE 'oauth%'")
        .execute(&mut *db_lock)
        .await
        .unwrap();
    let set_keys = vec![
        serde_json::from_value::<jsonwebtoken::jwk::Jwk>(public_jwk("test-key")).unwrap(),
        serde_json::from_value::<jsonwebtoken::jwk::Jwk>(public_jwk("test-key-2")).unwrap(),
        serde_json::from_value::<jsonwebtoken::jwk::Jwk>(public_jwk("test-key-3")).unwrap(),
    ];
    let fetcher = MockFetcher {
        set: JwkSet { keys: set_keys },
    };
    let aws_sts = MockServer::start().await;
    let root = std::env::temp_dir().join(format!("sap-oauth-test-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let auth = AuthService::new(store.clone(), AuthMode::Required)
        .with_oauth_config(OAuthConfig {
            issuer: "https://sap.test".into(),
            jwks_cache_ttl: std::time::Duration::from_secs(60),
            aws_sts_endpoint: Some(format!("{}/", aws_sts.uri())),
            ..OAuthConfig::default()
        })
        .with_jwks_fetcher(Arc::new(fetcher));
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
        aws_sts,
        root,
        server,
        _lock: db_lock,
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn assertion(claims: Value, alg: Algorithm, kid: &str) -> String {
    let mut header = Header::new(alg);
    header.kid = Some(kid.into());
    jsonwebtoken::encode(
        &header,
        &claims,
        &EncodingKey::from_rsa_pem(include_bytes!("fixtures/oidc-test-key.pem")).unwrap(),
    )
    .unwrap()
}

fn client_assertion(client_id: &str, jti: &str, aud: &str) -> String {
    let now = unix_now();
    assertion(
        json!({
            "iss": client_id,
            "sub": client_id,
            "aud": aud,
            "exp": now + 60,
            "iat": now,
            "jti": jti
        }),
        Algorithm::RS256,
        "test-key",
    )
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

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

struct SignedStsFixture {
    assertion: String,
    authorization: String,
    security_token: String,
}

fn signed_sts_fixture(
    access_key: &str,
    secret_key: &str,
    security_token: &str,
    region: &str,
    host: &str,
    amz_date: &str,
) -> SignedStsFixture {
    let date = &amz_date[..8];
    let content_type = "application/x-www-form-urlencoded";
    let signed_headers = "content-type;host;x-amz-date;x-amz-security-token";
    let canonical_headers = format!(
        "content-type:{content_type}\nhost:{host}\nx-amz-date:{amz_date}\nx-amz-security-token:{security_token}\n"
    );
    let canonical_request = format!(
        "POST\n/\n\n{canonical_headers}\n{signed_headers}\n{}",
        sha256_hex(AWS_STS_GET_CALLER_IDENTITY_BODY.as_bytes())
    );
    let scope = format!("{date}/{region}/sts/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );
    let mut key = hmac_sha256(format!("AWS4{secret_key}").as_bytes(), date.as_bytes());
    key = hmac_sha256(&key, region.as_bytes());
    key = hmac_sha256(&key, b"sts");
    key = hmac_sha256(&key, b"aws4_request");
    let signature: String = hmac_sha256(&key, string_to_sign.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={access_key}/{scope}, SignedHeaders={signed_headers}, Signature={signature}"
    );
    let assertion = json!({
        "authorization": authorization,
        "headers": {
            "content-type": content_type,
            "x-amz-date": amz_date,
            "x-amz-security-token": security_token,
        }
    })
    .to_string();
    SignedStsFixture {
        assertion,
        authorization,
        security_token: security_token.to_owned(),
    }
}

fn aws_sts_host(test: &TestServer) -> String {
    test.aws_sts
        .uri()
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .to_owned()
}

fn sts_date(offset_seconds: i64) -> String {
    let now = chrono::Utc::now() + chrono::Duration::seconds(offset_seconds);
    now.format("%Y%m%dT%H%M%SZ").to_string()
}

fn sts_identity_xml(arn: &str, account: &str) -> String {
    format!(
        "<GetCallerIdentityResponse xmlns=\"https://sts.amazonaws.com/doc/2011-06-15/\">\
         <GetCallerIdentityResult>\
         <Arn>{arn}</Arn>\
         <UserId>AROAIAMROLE:session</UserId>\
         <Account>{account}</Account>\
         </GetCallerIdentityResult>\
         <ResponseMetadata><RequestId>req-1</RequestId></ResponseMetadata>\
         </GetCallerIdentityResponse>"
    )
}

async fn mount_sts_ok(test: &TestServer, fixture: &SignedStsFixture, arn: &str, account: &str) {
    Mock::given(method("POST"))
        .and(path("/"))
        .and(header_regex(
            "authorization",
            fixture.authorization.as_str(),
        ))
        .and(header(
            "x-amz-security-token",
            fixture.security_token.as_str(),
        ))
        .and(body_string(AWS_STS_GET_CALLER_IDENTITY_BODY))
        .respond_with(ResponseTemplate::new(200).set_body_string(sts_identity_xml(arn, account)))
        .mount(&test.aws_sts)
        .await;
}

async fn mount_sts_status(test: &TestServer, fixture: &SignedStsFixture, status: u16, body: &str) {
    Mock::given(method("POST"))
        .and(path("/"))
        .and(header_regex(
            "authorization",
            fixture.authorization.as_str(),
        ))
        .and(header(
            "x-amz-security-token",
            fixture.security_token.as_str(),
        ))
        .respond_with(ResponseTemplate::new(status).set_body_string(body))
        .mount(&test.aws_sts)
        .await;
}

async fn aws_token_form(test: &TestServer, client_id: &str, assertion: &str) -> reqwest::Response {
    test.token_form(
        None,
        &[
            ("grant_type", "client_credentials"),
            ("client_id", client_id),
            ("client_assertion_type", CLIENT_ASSERTION_TYPE_AWS_STS),
            ("client_assertion", assertion),
        ],
    )
    .await
}

fn sts_fixture(test: &TestServer, security_token: &str, date: &str) -> SignedStsFixture {
    signed_sts_fixture(
        "TESTFIXTUREACCESSKEY",
        "fixture-secret-access-key",
        security_token,
        "us-east-1",
        &aws_sts_host(test),
        date,
    )
}

#[tokio::test]
async fn secret_clients_scopes_rotation_revocation_isolation_and_admin_denial() {
    let test = setup().await;
    let admin = test.admin_key().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tenant = test
        .create_tenant(&admin, &format!("oauth-secret-{suffix}"))
        .await;
    let (app_a, app_key_a) = test
        .create_app(&admin, &tenant, &format!("oauth-app-a-{suffix}"))
        .await;
    let (app_b, _) = test
        .create_app(&admin, &tenant, &format!("oauth-app-b-{suffix}"))
        .await;

    let created = test
        .create_client(
            &admin,
            json!({
                "app_id": app_a,
                "name": "secret-client",
                "client_type": "secret",
                "allowed_scopes": ["jobs:read", "live:use"]
            }),
        )
        .await;
    let client_id = created["client"]["id"].as_str().unwrap().to_owned();
    let secret = created["secret"].as_str().unwrap().to_owned();
    assert!(secret.starts_with("sapcs_"));

    // Stored secret is a hash, not the raw value.
    let stored_hash: Vec<u8> =
        sqlx::query_scalar("SELECT secret_hash FROM oauth_client_secrets WHERE client_id = $1")
            .bind(client_id.parse::<uuid::Uuid>().unwrap())
            .fetch_one(test.store.pool())
            .await
            .unwrap();
    assert_eq!(stored_hash.len(), 32);
    assert_ne!(stored_hash, secret.as_bytes().to_vec());

    // List and read never expose the secret.
    let listed: Value = test
        .client
        .get(format!(
            "{}/v1/admin/oauth-clients?app_id={app_a}",
            test.base
        ))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed["clients"].as_array().unwrap().len(), 1);
    assert!(listed["clients"][0].get("secret").is_none());
    let read: Value = test
        .client
        .get(format!("{}/v1/admin/oauth-clients/{client_id}", test.base))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(read.get("secret").is_none());

    // OAuth client management follows the scoped admin boundary and audits changes.
    let audit_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM admin_audit \
         WHERE action = 'oauth_client.create' AND target_type = 'oauth_client' AND target_id = $1",
    )
    .bind(&client_id)
    .fetch_one(test.store.pool())
    .await
    .unwrap();
    assert!(audit_rows >= 1);
    let read_only: Value = test
        .client
        .post(format!("{}/v1/admin/credentials", test.base))
        .bearer_auth(&admin)
        .json(&json!({"scopes": ["read_only"]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let read_only_key = read_only["key"].as_str().unwrap();
    assert_eq!(
        test.client
            .get(format!("{}/v1/admin/oauth-clients", test.base))
            .bearer_auth(read_only_key)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        test.client
            .get(format!("{}/v1/admin/oauth-clients/{client_id}", test.base))
            .bearer_auth(read_only_key)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        test.client
            .post(format!(
                "{}/v1/admin/oauth-clients/{client_id}/rotate",
                test.base
            ))
            .bearer_auth(read_only_key)
            .json(&json!({"overlap_seconds": 0}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        test.client
            .delete(format!("{}/v1/admin/oauth-clients/{client_id}", test.base))
            .bearer_auth(read_only_key)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );

    // Basic and post secrets both issue the same kind of short-lived token.
    let basic_response = test
        .token_form(
            Some((&client_id, &secret)),
            &[("grant_type", "client_credentials")],
        )
        .await;
    assert_eq!(basic_response.status(), 200);
    let token_body: Value = basic_response.json().await.unwrap();
    assert_eq!(token_body["token_type"], "Bearer");
    assert_eq!(token_body["expires_in"], 900);
    assert_eq!(token_body["scope"], "jobs:read live:use");
    let token = token_body["access_token"].as_str().unwrap().to_owned();
    assert!(token.starts_with("sapa_"));
    let token_hash: Vec<u8> = sqlx::query_scalar("SELECT token_hash FROM oauth_tokens LIMIT 1")
        .fetch_one(test.store.pool())
        .await
        .unwrap();
    assert_ne!(token_hash, token.as_bytes().to_vec());

    let post_response = test
        .token_form(
            None,
            &[
                ("grant_type", "client_credentials"),
                ("client_id", &client_id),
                ("client_secret", &secret),
            ],
        )
        .await;
    assert_eq!(post_response.status(), 200);

    // OAuth tokens work on public routes with app ownership isolation.
    let recording: Value = test
        .client
        .post(format!("{}/v1/recordings", test.base))
        .bearer_auth(&token)
        .json(&json!({"source": "live", "destination": "local"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let recording_id = recording["id"].as_str().unwrap().to_owned();
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings/{recording_id}", test.base))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // Scope requests are bounded by the client's allowed scopes.
    let limited = test
        .token_form(
            Some((&client_id, &secret)),
            &[("grant_type", "client_credentials"), ("scope", "jobs:read")],
        )
        .await;
    assert_eq!(limited.status(), 200);
    let limited_body: Value = limited.json().await.unwrap();
    assert_eq!(limited_body["scope"], "jobs:read");
    let read_only = limited_body["access_token"].as_str().unwrap();
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings", test.base))
            .bearer_auth(read_only)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        test.client
            .post(format!("{}/v1/recordings", test.base))
            .bearer_auth(read_only)
            .json(&json!({"source": "live", "destination": "local"}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    for scope in ["tts:use", "clients:manage", "unknown:scope"] {
        let denied = test
            .token_form(
                Some((&client_id, &secret)),
                &[("grant_type", "client_credentials"), ("scope", scope)],
            )
            .await;
        assert_eq!(denied.status(), 400, "scope {scope}");
        let body: Value = denied.json().await.unwrap();
        assert_eq!(body["error"], "invalid_scope");
    }

    // Another app's OAuth token cannot see app A's recording.
    let other = test
        .create_client(
            &admin,
            json!({
                "app_id": app_b,
                "name": "other-secret",
                "client_type": "secret",
                "allowed_scopes": ["jobs:read"]
            }),
        )
        .await;
    let other_token = test
        .access_token(
            other["client"]["id"].as_str().unwrap(),
            other["secret"].as_str().unwrap(),
        )
        .await;
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings/{recording_id}", test.base))
            .bearer_auth(&other_token)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    // Another tenant's OAuth token is also isolated.
    let other_tenant = test
        .create_tenant(&admin, &format!("oauth-other-tenant-{suffix}"))
        .await;
    let (other_tenant_app, _) = test
        .create_app(
            &admin,
            &other_tenant,
            &format!("oauth-other-tenant-app-{suffix}"),
        )
        .await;
    let other_tenant_client = test
        .create_client(
            &admin,
            json!({
                "app_id": other_tenant_app,
                "name": "other-tenant-secret",
                "client_type": "secret",
                "allowed_scopes": ["jobs:read"]
            }),
        )
        .await;
    let other_tenant_token = test
        .access_token(
            other_tenant_client["client"]["id"].as_str().unwrap(),
            other_tenant_client["secret"].as_str().unwrap(),
        )
        .await;
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings/{recording_id}", test.base))
            .bearer_auth(&other_tenant_token)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    // Rotation keeps the old secret valid during the overlap and revokes it immediately.
    let rotated: Value = test
        .client
        .post(format!(
            "{}/v1/admin/oauth-clients/{client_id}/rotate",
            test.base
        ))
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
    let secret2 = rotated["secret"].as_str().unwrap().to_owned();
    for candidate in [&secret, &secret2] {
        let response = test
            .token_form(
                Some((&client_id, candidate)),
                &[("grant_type", "client_credentials")],
            )
            .await;
        assert_eq!(response.status(), 200);
    }
    let rotated_again: Value = test
        .client
        .post(format!(
            "{}/v1/admin/oauth-clients/{client_id}/rotate",
            test.base
        ))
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
    let secret3 = rotated_again["secret"].as_str().unwrap().to_owned();
    for old in [&secret, &secret2] {
        let response = test
            .token_form(
                Some((&client_id, old)),
                &[("grant_type", "client_credentials")],
            )
            .await;
        assert_eq!(response.status(), 401);
    }
    assert_eq!(
        test.token_form(
            Some((&client_id, &secret3)),
            &[("grant_type", "client_credentials")]
        )
        .await
        .status(),
        200
    );

    // Revoking the client stops existing and new tokens immediately; API keys keep working.
    let revocable_token = test.access_token(&client_id, &secret3).await;
    let revoked: Value = test
        .client
        .delete(format!("{}/v1/admin/oauth-clients/{client_id}", test.base))
        .bearer_auth(&admin)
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
            .get(format!("{}/v1/recordings/{recording_id}", test.base))
            .bearer_auth(&revocable_token)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        test.token_form(
            Some((&client_id, &secret3)),
            &[("grant_type", "client_credentials")]
        )
        .await
        .status(),
        401
    );
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings/{recording_id}", test.base))
            .bearer_auth(&app_key_a)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // Tokens expire from DB state on the next request.
    let admin_created = test
        .create_client(
            &admin,
            json!({
                "app_id": app_a,
                "name": "expiry-client",
                "client_type": "secret",
                "allowed_scopes": ["jobs:read"]
            }),
        )
        .await;
    let expiry_token = test
        .access_token(
            admin_created["client"]["id"].as_str().unwrap(),
            admin_created["secret"].as_str().unwrap(),
        )
        .await;
    sqlx::query(
        "UPDATE oauth_tokens SET expires_at = now() - interval '1 second' \
         WHERE token_hash = $1",
    )
    .bind(hash_credential(&expiry_token))
    .execute(test.store.pool())
    .await
    .unwrap();
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings", test.base))
            .bearer_auth(&expiry_token)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );

    // A token with every app scope still gets 403 on every admin route.
    let admin_token_client = test
        .create_client(
            &admin,
            json!({
                "app_id": app_a,
                "name": "admin-denial",
                "client_type": "secret",
                "allowed_scopes": all_scopes().into_iter().filter(|scope| scope != "apps:manage" && scope != "clients:manage" && scope != "usage:read" && scope != "limits:manage").collect::<Vec<_>>()
            }),
        )
        .await;
    let oauth_token = test
        .access_token(
            admin_token_client["client"]["id"].as_str().unwrap(),
            admin_token_client["secret"].as_str().unwrap(),
        )
        .await;
    let admin_doc = sap_server::openapi::admin_document();
    let placeholder = uuid::Uuid::new_v4().to_string();
    let mut checked = 0;
    for (path, item) in admin_doc["paths"].as_object().unwrap() {
        for (method, operation) in item.as_object().unwrap() {
            if operation.get("operationId").is_none() {
                continue;
            }
            let path = path
                .split('/')
                .map(|segment| {
                    if segment.starts_with('{') && segment.ends_with('}') {
                        placeholder.as_str()
                    } else {
                        segment
                    }
                })
                .collect::<Vec<_>>()
                .join("/");
            let method = match method.as_str() {
                "get" => reqwest::Method::GET,
                "post" => reqwest::Method::POST,
                "patch" => reqwest::Method::PATCH,
                "put" => reqwest::Method::PUT,
                "delete" => reqwest::Method::DELETE,
                other => panic!("unexpected admin method {other}"),
            };
            let needs_body = matches!(
                method,
                reqwest::Method::POST | reqwest::Method::PATCH | reqwest::Method::PUT
            );
            let mut request = test
                .client
                .request(method, format!("{}{path}", test.base))
                .bearer_auth(&oauth_token);
            if needs_body {
                request = request.json(&json!({}));
            }
            let response = request.send().await.unwrap();
            assert_eq!(response.status(), 403, "admin route {path} was not denied");
            checked += 1;
        }
    }
    assert!(checked >= 15, "only checked {checked} admin routes");

    // Suspending a tenant blocks existing tokens and new issuance immediately.
    let tenant_id = tenant.parse::<uuid::Uuid>().unwrap();
    let tenant_token = test
        .access_token(
            admin_token_client["client"]["id"].as_str().unwrap(),
            admin_token_client["secret"].as_str().unwrap(),
        )
        .await;
    assert_eq!(
        test.client
            .post(format!(
                "{}/v1/admin/tenants/{tenant_id}/suspend",
                test.base
            ))
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings", test.base))
            .bearer_auth(&tenant_token)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        test.token_form(
            Some((
                admin_token_client["client"]["id"].as_str().unwrap(),
                admin_token_client["secret"].as_str().unwrap()
            )),
            &[("grant_type", "client_credentials")]
        )
        .await
        .status(),
        401
    );
    assert_eq!(
        test.client
            .post(format!(
                "{}/v1/admin/tenants/{tenant_id}/activate",
                test.base
            ))
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings", test.base))
            .bearer_auth(&tenant_token)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // Metadata endpoint is public and standards-oriented.
    let metadata: Value = test
        .client
        .get(format!(
            "{}/.well-known/oauth-authorization-server",
            test.base
        ))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(metadata["issuer"], "https://sap.test");
    assert_eq!(metadata["token_endpoint"], "https://sap.test/oauth/token");
    assert_eq!(
        metadata["grant_types_supported"],
        json!(["client_credentials"])
    );
    assert!(
        metadata["token_endpoint_auth_methods_supported"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == "client_secret_basic")
    );
    assert!(
        metadata["scopes_supported"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == "jobs:read")
    );

    // Unsupported grants and malformed requests use standard OAuth errors.
    let unsupported = test
        .token_form(
            Some((&client_id, &secret3)),
            &[("grant_type", "authorization_code")],
        )
        .await;
    assert_eq!(unsupported.status(), 400);
    let unsupported: Value = unsupported.json().await.unwrap();
    assert_eq!(unsupported["error"], "unsupported_grant_type");

    test.cleanup().await;
}

#[tokio::test]
async fn private_key_jwt_rotation_replay_algorithm_and_audience_rules() {
    let test = setup().await;
    let admin = test.admin_key().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tenant = test
        .create_tenant(&admin, &format!("oauth-pk-{suffix}"))
        .await;
    let (app, _) = test
        .create_app(&admin, &tenant, &format!("oauth-pk-app-{suffix}"))
        .await;

    // Reject weak/symmetric algorithms and private JWK material.
    let bad_alg = test
        .client
        .post(format!("{}/v1/admin/oauth-clients", test.base))
        .bearer_auth(&admin)
        .json(&json!({
            "app_id": app,
            "name": "bad-alg",
            "client_type": "private_key_jwt",
            "allowed_scopes": ["jobs:read"],
            "allowed_algorithms": ["HS256"],
            "jwks": [{"kid": "k", "alg": "RS256", "jwk": public_jwk("k")}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_alg.status(), 400);
    let mut private_jwk = public_jwk("private");
    private_jwk["d"] = json!("secret");
    let bad_key = test
        .client
        .post(format!("{}/v1/admin/oauth-clients", test.base))
        .bearer_auth(&admin)
        .json(&json!({
            "app_id": app,
            "name": "bad-key",
            "client_type": "private_key_jwt",
            "allowed_scopes": ["jobs:read"],
            "allowed_algorithms": ["RS256"],
            "jwks": [{"kid": "private", "alg": "RS256", "jwk": private_jwk}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_key.status(), 400);
    let internal_url = test
        .client
        .post(format!("{}/v1/admin/oauth-clients", test.base))
        .bearer_auth(&admin)
        .json(&json!({
            "app_id": app,
            "name": "internal-url",
            "client_type": "private_key_jwt",
            "allowed_scopes": ["jobs:read"],
            "allowed_algorithms": ["RS256"],
            "jwks_url": "https://127.0.0.1/jwks"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(internal_url.status(), 400);

    let created = test
        .create_client(
            &admin,
            json!({
                "app_id": app,
                "name": "signing-client",
                "client_type": "private_key_jwt",
                "allowed_scopes": ["jobs:read"],
                "allowed_algorithms": ["RS256"],
                "jwks": [{"kid": "test-key", "alg": "RS256", "jwk": public_jwk("test-key")}]
            }),
        )
        .await;
    let client_id = created["client"]["id"].as_str().unwrap().to_owned();
    assert!(created.get("secret").is_none());

    let valid_assertion = client_assertion(
        &client_id,
        &uuid::Uuid::new_v4().to_string(),
        "https://sap.test",
    );
    let response = assertion_token(&test, &client_id, &valid_assertion).await;
    assert_eq!(response.status(), 200);
    let token: Value = response.json().await.unwrap();
    let access = token["access_token"].as_str().unwrap();
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings", test.base))
            .bearer_auth(access)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // Replaying the exact same signed assertion fails.
    let replay = assertion_token(&test, &client_id, &valid_assertion).await;
    assert_eq!(replay.status(), 401);
    let replay_body: Value = replay.json().await.unwrap();
    assert_eq!(replay_body["error"], "invalid_client");

    // Wrong audience, issuer, subject, jti, expiry, and algorithm fail.
    let now = unix_now();
    let cases = [
        (
            "wrong-aud",
            assertion(
                json!({
                    "iss": client_id, "sub": client_id, "aud": "https://other.example",
                    "exp": now + 60, "jti": uuid::Uuid::new_v4().to_string()
                }),
                Algorithm::RS256,
                "test-key",
            ),
        ),
        (
            "wrong-iss",
            assertion(
                json!({
                    "iss": "other-client", "sub": client_id, "aud": "https://sap.test",
                    "exp": now + 60, "jti": uuid::Uuid::new_v4().to_string()
                }),
                Algorithm::RS256,
                "test-key",
            ),
        ),
        (
            "wrong-sub",
            assertion(
                json!({
                    "iss": client_id, "sub": "other-client", "aud": "https://sap.test",
                    "exp": now + 60, "jti": uuid::Uuid::new_v4().to_string()
                }),
                Algorithm::RS256,
                "test-key",
            ),
        ),
        (
            "no-jti",
            assertion(
                json!({
                    "iss": client_id, "sub": client_id, "aud": "https://sap.test",
                    "exp": now + 60
                }),
                Algorithm::RS256,
                "test-key",
            ),
        ),
        (
            "expired",
            assertion(
                json!({
                    "iss": client_id, "sub": client_id, "aud": "https://sap.test",
                    "exp": now - 120, "jti": uuid::Uuid::new_v4().to_string()
                }),
                Algorithm::RS256,
                "test-key",
            ),
        ),
        (
            "wrong-alg",
            assertion(
                json!({
                    "iss": client_id, "sub": client_id, "aud": "https://sap.test",
                    "exp": now + 60, "jti": uuid::Uuid::new_v4().to_string()
                }),
                Algorithm::RS512,
                "test-key",
            ),
        ),
    ];
    for (name, assertion_value) in cases {
        let response = assertion_token(&test, &client_id, &assertion_value).await;
        assert_eq!(response.status(), 401, "case {name}");
    }

    // Rotation adds a key and keeps both keys valid during overlap.
    let rotated: Value = test
        .client
        .post(format!(
            "{}/v1/admin/oauth-clients/{client_id}/rotate",
            test.base
        ))
        .bearer_auth(&admin)
        .json(&json!({
            "overlap_seconds": 3600,
            "jwk": {"kid": "test-key-2", "alg": "RS256", "jwk": public_jwk("test-key-2")}
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rotated["key"]["kid"], "test-key-2");
    assert!(rotated.get("secret").is_none());
    for kid in ["test-key", "test-key-2"] {
        let now = unix_now();
        let signed = assertion(
            json!({
                "iss": client_id,
                "sub": client_id,
                "aud": "https://sap.test/oauth/token",
                "exp": now + 60,
                "iat": now,
                "jti": uuid::Uuid::new_v4().to_string()
            }),
            Algorithm::RS256,
            kid,
        );
        assert_eq!(
            assertion_token(&test, &client_id, &signed).await.status(),
            200,
            "kid {kid}"
        );
    }
    let rotated_again: Value = test
        .client
        .post(format!(
            "{}/v1/admin/oauth-clients/{client_id}/rotate",
            test.base
        ))
        .bearer_auth(&admin)
        .json(&json!({
            "overlap_seconds": 0,
            "jwk": {"kid": "test-key-3", "alg": "RS256", "jwk": public_jwk("test-key-3")}
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rotated_again["key"]["kid"], "test-key-3");
    for kid in ["test-key", "test-key-2"] {
        let now = unix_now();
        let signed = assertion(
            json!({
                "iss": client_id, "sub": client_id, "aud": "https://sap.test",
                "exp": now + 60, "jti": uuid::Uuid::new_v4().to_string()
            }),
            Algorithm::RS256,
            kid,
        );
        assert_eq!(
            assertion_token(&test, &client_id, &signed).await.status(),
            401
        );
    }
    let now = unix_now();
    let newest = assertion(
        json!({
            "iss": client_id, "sub": client_id, "aud": "https://sap.test",
            "exp": now + 60, "jti": uuid::Uuid::new_v4().to_string()
        }),
        Algorithm::RS256,
        "test-key-3",
    );
    assert_eq!(
        assertion_token(&test, &client_id, &newest).await.status(),
        200
    );

    // A JWKS URL client verifies assertions through the configured fetcher.
    let url_client = test
        .create_client(
            &admin,
            json!({
                "app_id": app,
                "name": "jwks-url-client",
                "client_type": "private_key_jwt",
                "allowed_scopes": ["jobs:read"],
                "allowed_algorithms": ["RS256"],
                "jwks_url": "https://issuer.example/jwks"
            }),
        )
        .await;
    let url_client_id = url_client["client"]["id"].as_str().unwrap().to_owned();
    let signed = client_assertion(
        &url_client_id,
        &uuid::Uuid::new_v4().to_string(),
        "https://sap.test",
    );
    assert_eq!(
        assertion_token(&test, &url_client_id, &signed)
            .await
            .status(),
        200
    );
    let unknown_kid = assertion(
        json!({
            "iss": url_client_id, "sub": url_client_id, "aud": "https://sap.test",
            "exp": now + 60, "jti": uuid::Uuid::new_v4().to_string()
        }),
        Algorithm::RS256,
        "unknown-kid",
    );
    assert_eq!(
        assertion_token(&test, &url_client_id, &unknown_kid)
            .await
            .status(),
        401
    );

    test.cleanup().await;
}

#[tokio::test]
async fn workload_clients_trust_rules_replay_and_validation() {
    let test = setup().await;
    let admin = test.admin_key().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tenant = test
        .create_tenant(&admin, &format!("oauth-workload-{suffix}"))
        .await;
    let (app, _) = test
        .create_app(&admin, &tenant, &format!("oauth-workload-app-{suffix}"))
        .await;

    for body in [
        json!({
            "app_id": app,
            "name": "open-pattern",
            "client_type": "workload",
            "allowed_scopes": ["jobs:read"],
            "allowed_algorithms": ["RS256"],
            "jwks_url": "https://issuer.example/jwks",
            "workload_issuer": "https://token.actions.githubusercontent.com",
            "workload_audience": "sap",
            "workload_subject_patterns": ["*"]
        }),
        json!({
            "app_id": app,
            "name": "open-repo-pattern",
            "client_type": "workload",
            "allowed_scopes": ["jobs:read"],
            "allowed_algorithms": ["RS256"],
            "jwks_url": "https://issuer.example/jwks",
            "workload_issuer": "https://token.actions.githubusercontent.com",
            "workload_audience": "sap",
            "workload_subject_patterns": ["repo:*/*"]
        }),
        json!({
            "app_id": app,
            "name": "missing-issuer",
            "client_type": "workload",
            "allowed_scopes": ["jobs:read"],
            "allowed_algorithms": ["RS256"],
            "jwks_url": "https://issuer.example/jwks",
            "workload_audience": "sap",
            "workload_subject_patterns": ["repo:octo-org/octo-repo:*"]
        }),
        json!({
            "app_id": app,
            "name": "internal-jwks",
            "client_type": "workload",
            "allowed_scopes": ["jobs:read"],
            "allowed_algorithms": ["RS256"],
            "jwks_url": "https://169.254.169.254/jwks",
            "workload_issuer": "https://token.actions.githubusercontent.com",
            "workload_audience": "sap",
            "workload_subject_patterns": ["repo:octo-org/octo-repo:*"]
        }),
    ] {
        let response = test
            .client
            .post(format!("{}/v1/admin/oauth-clients", test.base))
            .bearer_auth(&admin)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            400,
            "accepted invalid workload config: {body}"
        );
    }

    let created = test
        .create_client(
            &admin,
            json!({
                "app_id": app,
                "name": "github-actions",
                "client_type": "workload",
                "allowed_scopes": ["jobs:read"],
                "allowed_algorithms": ["RS256"],
                "jwks_url": "https://issuer.example/jwks",
                "workload_issuer": "https://token.actions.githubusercontent.com",
                "workload_audience": "sap",
                "workload_subject_patterns": ["repo:octo-org/octo-repo:*"]
            }),
        )
        .await;
    let client_id = created["client"]["id"].as_str().unwrap().to_owned();
    assert!(created.get("secret").is_none());

    let now = unix_now();
    let good_subject = "repo:octo-org/octo-repo:ref:refs/heads/main";
    let token_value = |iss: &str,
                       aud: &str,
                       sub: &str,
                       jti: Option<&str>,
                       alg: Algorithm,
                       kid: &str,
                       exp: i64| {
        let mut claims = json!({
            "iss": iss,
            "aud": aud,
            "sub": sub,
            "exp": exp,
            "iat": now
        });
        if let Some(jti) = jti {
            claims["jti"] = json!(jti);
        }
        assertion(claims, alg, kid)
    };
    let valid = token_value(
        "https://token.actions.githubusercontent.com",
        "sap",
        good_subject,
        Some(&uuid::Uuid::new_v4().to_string()),
        Algorithm::RS256,
        "test-key",
        now + 60,
    );
    let response = assertion_token(&test, &client_id, &valid).await;
    assert_eq!(response.status(), 200);
    let body: Value = response.json().await.unwrap();
    let access = body["access_token"].as_str().unwrap();
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings", test.base))
            .bearer_auth(access)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        assertion_token(&test, &client_id, &valid).await.status(),
        401,
        "replayed workload token"
    );

    let cases = [
        (
            "wrong-issuer",
            token_value(
                "https://other-issuer.example",
                "sap",
                good_subject,
                Some(&uuid::Uuid::new_v4().to_string()),
                Algorithm::RS256,
                "test-key",
                now + 60,
            ),
        ),
        (
            "wrong-audience",
            token_value(
                "https://token.actions.githubusercontent.com",
                "other",
                good_subject,
                Some(&uuid::Uuid::new_v4().to_string()),
                Algorithm::RS256,
                "test-key",
                now + 60,
            ),
        ),
        (
            "wrong-subject",
            token_value(
                "https://token.actions.githubusercontent.com",
                "sap",
                "repo:other-org/other-repo:ref:refs/heads/main",
                Some(&uuid::Uuid::new_v4().to_string()),
                Algorithm::RS256,
                "test-key",
                now + 60,
            ),
        ),
        (
            "missing-jti",
            token_value(
                "https://token.actions.githubusercontent.com",
                "sap",
                good_subject,
                None,
                Algorithm::RS256,
                "test-key",
                now + 60,
            ),
        ),
        (
            "wrong-alg",
            token_value(
                "https://token.actions.githubusercontent.com",
                "sap",
                good_subject,
                Some(&uuid::Uuid::new_v4().to_string()),
                Algorithm::RS512,
                "test-key",
                now + 60,
            ),
        ),
        (
            "expired",
            token_value(
                "https://token.actions.githubusercontent.com",
                "sap",
                good_subject,
                Some(&uuid::Uuid::new_v4().to_string()),
                Algorithm::RS256,
                "test-key",
                now - 120,
            ),
        ),
    ];
    for (name, value) in cases {
        assert_eq!(
            assertion_token(&test, &client_id, &value).await.status(),
            401,
            "case {name}"
        );
    }

    test.cleanup().await;
}

#[tokio::test]
async fn failed_attempts_are_rate_limited_without_locking_out_valid_client() {
    let test = setup().await;
    let admin = test.admin_key().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tenant = test
        .create_tenant(&admin, &format!("oauth-limit-{suffix}"))
        .await;
    let (app, _) = test
        .create_app(&admin, &tenant, &format!("oauth-limit-app-{suffix}"))
        .await;
    let created = test
        .create_client(
            &admin,
            json!({
                "app_id": app,
                "name": "rate-limit-client",
                "client_type": "secret",
                "allowed_scopes": ["jobs:read"]
            }),
        )
        .await;
    let client_id = created["client"]["id"].as_str().unwrap().to_owned();
    let secret = created["secret"].as_str().unwrap().to_owned();

    let mut saw_limited = false;
    for _ in 0..25 {
        let response = test
            .token_form(
                Some((&client_id, "wrong-secret")),
                &[("grant_type", "client_credentials")],
            )
            .await;
        let status = response.status();
        if status == 429 {
            saw_limited = true;
            assert_eq!(response.headers()["retry-after"], "60");
            let body: Value = response.json().await.unwrap();
            assert_eq!(body["error"], "temporarily_unavailable");
            break;
        }
        assert_eq!(status, 401);
    }
    assert!(saw_limited, "failed attempts were never rate limited");

    // Even while the failure counter is tripped, valid credentials still work.
    let response = test
        .token_form(
            Some((&client_id, &secret)),
            &[("grant_type", "client_credentials")],
        )
        .await;
    assert_eq!(response.status(), 200);
    let body: Value = response.json().await.unwrap();
    assert!(body["access_token"].as_str().unwrap().starts_with("sapa_"));

    test.cleanup().await;
}

#[tokio::test]
async fn aws_role_allowlist_exchange_scopes_isolation_audit_and_revocation() {
    let test = setup().await;
    let admin = test.admin_key().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tenant = test
        .create_tenant(&admin, &format!("oauth-aws-{suffix}"))
        .await;
    let (app_a, app_key_a) = test
        .create_app(&admin, &tenant, &format!("oauth-aws-app-a-{suffix}"))
        .await;
    let (app_b, _) = test
        .create_app(&admin, &tenant, &format!("oauth-aws-app-b-{suffix}"))
        .await;

    // Invalid and broad role mappings are rejected.
    for role_arn in [
        "arn:aws:iam::111122223333:role/*",
        "arn:aws:iam::111122223333:role/sap-*",
        "arn:aws:iam::111122223333:role/../sap",
        "arn:aws:iam::111122223333:user/sap",
        "arn:aws:iam::111122223333:role/",
        "arn:example:iam::111122223333:role/sap",
        "*",
    ] {
        let response = test
            .client
            .post(format!("{}/v1/admin/oauth-clients", test.base))
            .bearer_auth(&admin)
            .json(&json!({
                "app_id": app_a,
                "name": "bad-role",
                "client_type": "aws_role",
                "allowed_scopes": ["jobs:read"],
                "aws_role_arn": role_arn,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400, "accepted bad role ARN {role_arn}");
    }
    let trailing = test
        .client
        .post(format!("{}/v1/admin/oauth-clients", test.base))
        .bearer_auth(&admin)
        .json(&json!({
            "app_id": app_a,
            "name": "role-with-algs",
            "client_type": "aws_role",
            "allowed_scopes": ["jobs:read"],
            "aws_role_arn": "arn:aws:iam::111122223333:role/sap-app",
            "allowed_algorithms": ["RS256"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(trailing.status(), 400);

    let role_name_1 = format!("sap-app-{suffix}");
    let role_name_2 = format!("sap-app-2-{suffix}");
    let other_role_name = format!("other-app-{suffix}");
    let role_arn_1 = format!("arn:aws:iam::111122223333:role/team/{role_name_1}");
    let role_arn_2 = format!("arn:aws:iam::111122223333:role/{role_name_2}");
    let other_role_arn = format!("arn:aws:iam::111122223333:role/{other_role_name}");
    let created = test
        .create_client(
            &admin,
            json!({
                "app_id": app_a,
                "name": "aws-role-assume",
                "client_type": "aws_role",
                "allowed_scopes": ["jobs:read", "live:use"],
                "aws_role_arn": role_arn_1,
            }),
        )
        .await;
    let role_client_1 = created["client"]["id"].as_str().unwrap().to_owned();
    assert!(created.get("secret").is_none());
    assert_eq!(created["client"]["aws_role_arn"], role_arn_1.as_str());
    let duplicate = test
        .client
        .post(format!("{}/v1/admin/oauth-clients", test.base))
        .bearer_auth(&admin)
        .json(&json!({
            "app_id": app_b,
            "name": "duplicate-role",
            "client_type": "aws_role",
            "allowed_scopes": ["jobs:read"],
            "aws_role_arn": role_arn_1,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(duplicate.status(), 409);

    // Several roles can map to the same app.
    let role2 = test
        .create_client(
            &admin,
            json!({
                "app_id": app_a,
                "name": "aws-role-secondary",
                "client_type": "aws_role",
                "allowed_scopes": ["jobs:read"],
                "aws_role_arn": role_arn_2,
            }),
        )
        .await;
    let role_client_2 = role2["client"]["id"].as_str().unwrap().to_owned();
    let other = test
        .create_client(
            &admin,
            json!({
                "app_id": app_b,
                "name": "aws-role-other-app",
                "client_type": "aws_role",
                "allowed_scopes": ["jobs:read"],
                "aws_role_arn": other_role_arn,
            }),
        )
        .await;
    let other_client = other["client"]["id"].as_str().unwrap().to_owned();

    let audit_role_arn: Option<String> = sqlx::query_scalar(
        "SELECT details #>> '{after,aws_role_arn}' FROM admin_audit \
         WHERE action = 'oauth_client.create' AND target_type = 'oauth_client' \
           AND target_id = $1",
    )
    .bind(&role_client_1)
    .fetch_optional(test.store.pool())
    .await
    .unwrap();
    assert_eq!(audit_role_arn.as_deref(), Some(role_arn_1.as_str()));

    // Exchange a signed STS GetCallerIdentity request for a normal sap token.
    let date = sts_date(0);
    let fixture1 = sts_fixture(&test, "session-token-role-1", &date);
    let assumed_1 =
        format!("arn:aws:sts::111122223333:assumed-role/{role_name_1}/worker-session-1");
    mount_sts_ok(&test, &fixture1, &assumed_1, "111122223333").await;
    let response = aws_token_form(&test, &role_client_1, &fixture1.assertion).await;
    let status = response.status();
    let text = response.text().await.unwrap();
    assert_eq!(status, 200, "token exchange failed: {text}");
    let body: Value = serde_json::from_str(&text).unwrap();
    let role_token_1 = body["access_token"].as_str().unwrap().to_owned();
    assert!(role_token_1.starts_with("sapa_"));
    assert_eq!(body["expires_in"], 900);
    assert_eq!(body["scope"], "jobs:read live:use");

    // No AWS secrets or client secret/key rows are stored for the role client.
    let secret_rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM oauth_client_secrets WHERE client_id = $1")
            .bind(role_client_1.parse::<uuid::Uuid>().unwrap())
            .fetch_one(test.store.pool())
            .await
            .unwrap();
    let key_rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM oauth_client_keys WHERE client_id = $1")
            .bind(role_client_1.parse::<uuid::Uuid>().unwrap())
            .fetch_one(test.store.pool())
            .await
            .unwrap();
    assert_eq!(secret_rows, 0);
    assert_eq!(key_rows, 0);
    let replay_rows: Vec<String> =
        sqlx::query_scalar("SELECT jti FROM oauth_assertion_replays WHERE client_id = $1")
            .bind(role_client_1.parse::<uuid::Uuid>().unwrap())
            .fetch_all(test.store.pool())
            .await
            .unwrap();
    assert!(!replay_rows.is_empty());
    assert!(
        replay_rows
            .iter()
            .all(|jti| jti.starts_with("aws-sts:") && !jti.contains("ASIAFIXTURE"))
    );
    let stored_tokens: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT token_hash FROM oauth_tokens WHERE client_id = $1")
            .bind(role_client_1.parse::<uuid::Uuid>().unwrap())
            .fetch_all(test.store.pool())
            .await
            .unwrap();
    assert!(stored_tokens.iter().all(|hash| hash.len() == 32));

    // Tokens use normal app isolation, scopes, and never reach admin routes.
    let recording: Value = test
        .client
        .post(format!("{}/v1/recordings", test.base))
        .bearer_auth(&app_key_a)
        .json(&json!({"source": "live", "destination": "local"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let recording_id = recording["id"].as_str().unwrap().to_owned();
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings/{recording_id}", test.base))
            .bearer_auth(&role_token_1)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        test.client
            .get(format!("{}/v1/admin/tenants", test.base))
            .bearer_auth(&role_token_1)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let limited = test
        .token_form(
            None,
            &[
                ("grant_type", "client_credentials"),
                ("client_id", &role_client_1),
                ("client_assertion_type", CLIENT_ASSERTION_TYPE_AWS_STS),
                ("client_assertion", &fixture1.assertion),
                ("scope", "jobs:read"),
            ],
        )
        .await;
    // Replaying the same signed STS request is rejected even with a different scope.
    assert_eq!(limited.status(), 401);
    let date2 = sts_date(0);
    let fixture_scoped = sts_fixture(&test, "session-token-role-1b", &date2);
    mount_sts_ok(
        &test,
        &fixture_scoped,
        &format!("arn:aws:sts::111122223333:assumed-role/{role_name_1}/worker-session-1b"),
        "111122223333",
    )
    .await;
    let limited = test
        .token_form(
            None,
            &[
                ("grant_type", "client_credentials"),
                ("client_id", &role_client_1),
                ("client_assertion_type", CLIENT_ASSERTION_TYPE_AWS_STS),
                ("client_assertion", &fixture_scoped.assertion),
                ("scope", "jobs:read"),
            ],
        )
        .await;
    assert_eq!(limited.status(), 200);
    let limited_body: Value = limited.json().await.unwrap();
    assert_eq!(limited_body["scope"], "jobs:read");
    let read_token = limited_body["access_token"].as_str().unwrap();
    assert_eq!(
        test.client
            .post(format!("{}/v1/recordings", test.base))
            .bearer_auth(read_token)
            .json(&json!({"source": "live", "destination": "local"}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let fixture_bad_scope = sts_fixture(&test, "session-token-bad-scope", &sts_date(0));
    mount_sts_ok(
        &test,
        &fixture_bad_scope,
        &format!("arn:aws:sts::111122223333:assumed-role/{role_name_1}/worker-bad-scope"),
        "111122223333",
    )
    .await;
    let denied_scope = test
        .token_form(
            None,
            &[
                ("grant_type", "client_credentials"),
                ("client_id", &role_client_1),
                ("client_assertion_type", CLIENT_ASSERTION_TYPE_AWS_STS),
                ("client_assertion", &fixture_bad_scope.assertion),
                ("scope", "tts:use"),
            ],
        )
        .await;
    assert_eq!(denied_scope.status(), 400);
    assert_eq!(
        denied_scope.json::<Value>().await.unwrap()["error"],
        "invalid_scope"
    );

    // The second role mapping issues tokens for the same app; another app is isolated.
    let fixture2 = sts_fixture(&test, "session-token-role-2", &sts_date(0));
    mount_sts_ok(
        &test,
        &fixture2,
        &format!("arn:aws:sts::111122223333:assumed-role/{role_name_2}/worker-session-2"),
        "111122223333",
    )
    .await;
    let role2_response = aws_token_form(&test, &role_client_2, &fixture2.assertion).await;
    assert_eq!(role2_response.status(), 200);
    let role2_token: Value = role2_response.json().await.unwrap();
    let role2_access = role2_token["access_token"].as_str().unwrap();
    assert_eq!(role2_token["scope"], "jobs:read");
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings/{recording_id}", test.base))
            .bearer_auth(role2_access)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let other_fixture = sts_fixture(&test, "session-token-other-app", &sts_date(0));
    mount_sts_ok(
        &test,
        &other_fixture,
        &format!("arn:aws:sts::111122223333:assumed-role/{other_role_name}/worker-other"),
        "111122223333",
    )
    .await;
    let other_response = aws_token_form(&test, &other_client, &other_fixture.assertion).await;
    assert_eq!(other_response.status(), 200);
    let other_token: Value = other_response.json().await.unwrap();
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings/{recording_id}", test.base))
            .bearer_auth(other_token["access_token"].as_str().unwrap())
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    // Role mappings have no rotating credential.
    let rotate = test
        .client
        .post(format!(
            "{}/v1/admin/oauth-clients/{role_client_1}/rotate",
            test.base
        ))
        .bearer_auth(&admin)
        .json(&json!({"overlap_seconds": 0}))
        .send()
        .await
        .unwrap();
    assert_eq!(rotate.status(), 400);

    // Revoking the role client stops existing and new tokens immediately.
    assert_eq!(
        test.client
            .delete(format!(
                "{}/v1/admin/oauth-clients/{role_client_1}",
                test.base
            ))
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings/{recording_id}", test.base))
            .bearer_auth(&role_token_1)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let revoked_fixture = sts_fixture(&test, "session-token-revoked", &sts_date(0));
    mount_sts_ok(
        &test,
        &revoked_fixture,
        &format!("arn:aws:sts::111122223333:assumed-role/{role_name_1}/worker-revoked"),
        "111122223333",
    )
    .await;
    assert_eq!(
        aws_token_form(&test, &role_client_1, &revoked_fixture.assertion)
            .await
            .status(),
        401
    );
    let revoked_audit: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM admin_audit \
         WHERE action = 'oauth_client.revoke' AND target_type = 'oauth_client' AND target_id = $1",
    )
    .bind(&role_client_1)
    .fetch_one(test.store.pool())
    .await
    .unwrap();
    assert!(revoked_audit >= 1);
    let audit_text: String = sqlx::query_scalar(
        "SELECT coalesce(string_agg(details::text, ' '), '') FROM admin_audit \
         WHERE target_type = 'oauth_client' AND target_id = $1",
    )
    .bind(&role_client_1)
    .fetch_one(test.store.pool())
    .await
    .unwrap();
    assert!(!audit_text.contains("session-token"));
    assert!(!audit_text.contains("sapa_"));

    // Suspending the tenant blocks existing tokens and new issuance.
    let tenant_id = tenant.parse::<uuid::Uuid>().unwrap();
    assert_eq!(
        test.client
            .post(format!(
                "{}/v1/admin/tenants/{tenant_id}/suspend",
                test.base
            ))
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings/{recording_id}", test.base))
            .bearer_auth(role2_access)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let suspended_fixture = sts_fixture(&test, "session-token-suspended", &sts_date(0));
    mount_sts_ok(
        &test,
        &suspended_fixture,
        &format!("arn:aws:sts::111122223333:assumed-role/{role_name_2}/worker-suspended"),
        "111122223333",
    )
    .await;
    assert_eq!(
        aws_token_form(&test, &role_client_2, &suspended_fixture.assertion)
            .await
            .status(),
        401
    );

    test.cleanup().await;
}

#[tokio::test]
async fn aws_role_rejects_replay_spoof_timestamp_and_expired_credentials() {
    let test = setup().await;
    let admin = test.admin_key().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tenant = test
        .create_tenant(&admin, &format!("oauth-aws-reject-{suffix}"))
        .await;
    let (app, _) = test
        .create_app(&admin, &tenant, &format!("oauth-aws-reject-app-{suffix}"))
        .await;
    let role_name = format!("sap-app-{suffix}");
    let role_arn = format!("arn:aws:iam::222222222222:role/team/{role_name}");
    let created = test
        .create_client(
            &admin,
            json!({
                "app_id": app,
                "name": "aws-role-reject",
                "client_type": "aws_role",
                "allowed_scopes": ["jobs:read"],
                "aws_role_arn": role_arn,
            }),
        )
        .await;
    let client_id = created["client"]["id"].as_str().unwrap().to_owned();

    let fixture = sts_fixture(&test, "session-token-valid", &sts_date(0));
    mount_sts_ok(
        &test,
        &fixture,
        &format!("arn:aws:sts::222222222222:assumed-role/{role_name}/worker-1"),
        "222222222222",
    )
    .await;
    assert_eq!(
        aws_token_form(&test, &client_id, &fixture.assertion)
            .await
            .status(),
        200
    );
    let replay = aws_token_form(&test, &client_id, &fixture.assertion).await;
    assert_eq!(replay.status(), 401);
    assert_eq!(
        replay.json::<Value>().await.unwrap()["error"],
        "invalid_client"
    );

    // A stale or future-dated signed request is rejected before delivery.
    let stale_date = sts_date(-600);
    let stale = sts_fixture(&test, "session-token-stale", &stale_date);
    mount_sts_ok(
        &test,
        &stale,
        &format!("arn:aws:sts::222222222222:assumed-role/{role_name}/worker-stale"),
        "222222222222",
    )
    .await;
    assert_eq!(
        aws_token_form(&test, &client_id, &stale.assertion)
            .await
            .status(),
        401
    );
    let future = sts_fixture(&test, "session-token-future", &sts_date(600));
    mount_sts_ok(
        &test,
        &future,
        &format!("arn:aws:sts::222222222222:assumed-role/{role_name}/worker-future"),
        "222222222222",
    )
    .await;
    assert_eq!(
        aws_token_form(&test, &client_id, &future.assertion)
            .await
            .status(),
        401
    );

    // STS rejects expired temporary credentials; sap returns invalid_client.
    let expired = sts_fixture(&test, "session-token-expired", &sts_date(0));
    mount_sts_status(
        &test,
        &expired,
        403,
        "<ErrorResponse xmlns=\"https://sts.amazonaws.com/doc/2011-06-15/\">\
         <Error><Type>Sender</Type><Code>ExpiredToken</Code>\
         <Message>The security token included in the request is expired</Message></Error>\
         <RequestId>req-expired</RequestId></ErrorResponse>",
    )
    .await;
    assert_eq!(
        aws_token_form(&test, &client_id, &expired.assertion)
            .await
            .status(),
        401
    );

    // STS identity for a different role, account, or non-role principal is rejected.
    for (index, (arn, account)) in [
        (
            "arn:aws:sts::222222222222:assumed-role/other-role/session",
            "222222222222",
        ),
        (
            "arn:aws:sts::999999999999:assumed-role/sap-app/session",
            "999999999999",
        ),
        ("arn:aws:iam::222222222222:user/sap-user", "222222222222"),
        (
            "arn:aws-cn:sts::222222222222:assumed-role/sap-app/session",
            "222222222222",
        ),
    ]
    .iter()
    .enumerate()
    {
        let fixture = sts_fixture(&test, &format!("session-token-spoof-{index}"), &sts_date(0));
        mount_sts_ok(&test, &fixture, arn, account).await;
        let response = aws_token_form(&test, &client_id, &fixture.assertion).await;
        assert_eq!(response.status(), 401, "accepted spoofed identity {arn}");
    }

    // Wrong client mapping, malformed authorization, and unsigned/extra headers fail.
    let other = test
        .create_client(
            &admin,
            json!({
                "app_id": app,
                "name": "aws-role-other",
                "client_type": "aws_role",
                "allowed_scopes": ["jobs:read"],
                "aws_role_arn": format!("arn:aws:iam::222222222222:role/other-{suffix}"),
            }),
        )
        .await;
    let other_client = other["client"]["id"].as_str().unwrap();
    let wrong_mapping = sts_fixture(&test, "session-token-wrong-mapping", &sts_date(0));
    mount_sts_ok(
        &test,
        &wrong_mapping,
        &format!("arn:aws:sts::222222222222:assumed-role/{role_name}/worker-wrong"),
        "222222222222",
    )
    .await;
    assert_eq!(
        aws_token_form(&test, other_client, &wrong_mapping.assertion)
            .await
            .status(),
        401
    );
    let malformed = json!({
        "authorization": "AWS4-HMAC-SHA256 Credential=TESTFIXTUREACCESSKEY/20260101/us-east-1/ec2/aws4_request, SignedHeaders=host;x-amz-date;x-amz-security-token, Signature=0000000000000000000000000000000000000000000000000000000000000000",
        "headers": {
            "x-amz-date": "20260101T000000Z",
            "x-amz-security-token": "token"
        }
    })
    .to_string();
    assert_eq!(
        aws_token_form(&test, &client_id, &malformed).await.status(),
        401
    );
    let mut tampered: Value = serde_json::from_str(&fixture.assertion).unwrap();
    tampered["headers"]
        .as_object_mut()
        .unwrap()
        .remove("x-amz-security-token");
    assert_eq!(
        aws_token_form(&test, &client_id, &tampered.to_string())
            .await
            .status(),
        401
    );
    let host_date = sts_date(0);
    let expected_host = sts_fixture(&test, "session-token-host-mismatch", &host_date);
    mount_sts_ok(
        &test,
        &expected_host,
        &format!("arn:aws:sts::222222222222:assumed-role/{role_name}/worker-host"),
        "222222222222",
    )
    .await;
    let signed_host_mismatch = signed_sts_fixture(
        "TESTFIXTUREACCESSKEY",
        "fixture-secret-access-key",
        "session-token-host-mismatch",
        "us-east-1",
        "sts.us-west-2.amazonaws.com",
        &host_date,
    );
    assert_eq!(
        aws_token_form(&test, &client_id, &signed_host_mismatch.assertion)
            .await
            .status(),
        401
    );

    test.cleanup().await;
}
