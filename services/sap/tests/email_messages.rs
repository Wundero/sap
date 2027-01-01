use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{ApiKeyId, TenantId, TenantState};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, generate_api_key, hash_credential};
use sap_server::email::catalog::{self, EmailBranding};
use sap_server::email::{
    EmailBackend, EmailBackendConfig, EmailConfig, EmailError, EmailMessagesConfig, EmailRuntime,
    OutboundEmail, SecretSource, SendReceipt, SmtpConfig, SmtpTlsMode,
};
use sap_store::{EmailMessageKind, Store, hash_email_token};
use serde_json::{Value, json};
use uuid::Uuid;

const EMAIL_KEY: [u8; 32] = [9; 32];
const WEBHOOK_KEY: [u8; 32] = [7; 32];
const PANEL_URL: &str = "https://panel.example.test";
const ADMIN_URL: &str = "https://admin.example.test";

static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn db_url() -> String {
    std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_email_messages_test".into())
}

fn config() -> EmailMessagesConfig {
    EmailMessagesConfig {
        branding: EmailBranding {
            name: "Example SAP".into(),
            logo_url: Some("https://static.example.test/logo.svg".into()),
            primary_color: "#112233".into(),
            background_color: "#f0f1f2".into(),
            text_color: "#202020".into(),
        },
        panel_url: Some(PANEL_URL.into()),
        admin_url: Some(ADMIN_URL.into()),
        support_url: Some("https://support.example.test".into()),
        admin_addresses: vec![format!("ops-{}@example.test", Uuid::new_v4().simple())],
        address_hourly_limit: 20,
        tenant_hourly_limit: 50,
        ..EmailMessagesConfig::default()
    }
}

fn runtime(messages: EmailMessagesConfig) -> Arc<EmailRuntime> {
    let config = EmailConfig {
        backend: EmailBackendConfig::Smtp(SmtpConfig {
            host: "localhost".into(),
            port: 1025,
            tls: SmtpTlsMode::StartTls,
            username: None,
            password: SecretSource::Env("SAP_SMTP_PASSWORD".into()),
            ca_file: None,
        }),
        from_address: "sap@example.com".into(),
        reply_to_address: None,
        rate_limit_per_second: 10,
        retention_seconds: 86_400,
        messages,
    };
    Arc::new(EmailRuntime::with_backend(
        config,
        Arc::new(NoopBackend),
        None,
    ))
}

struct NoopBackend;

#[async_trait]
impl EmailBackend for NoopBackend {
    async fn send(&self, _message: &OutboundEmail) -> Result<SendReceipt, EmailError> {
        Ok(SendReceipt {
            provider_message_id: "noop".into(),
        })
    }

    fn name(&self) -> &'static str {
        "smtp"
    }
}

struct TestServer {
    store: Store,
    client: reqwest::Client,
    base: String,
    server: tokio::task::JoinHandle<()>,
    root: std::path::PathBuf,
    tenant: TenantId,
    key: String,
    messages: EmailMessagesConfig,
}

impl TestServer {
    async fn cleanup(self) {
        self.server.abort();
        let _ = tokio::fs::remove_dir_all(self.root).await;
    }
}

async fn setup(messages: EmailMessagesConfig) -> TestServer {
    let url = db_url();
    let store = Store::connect_with_keys(&url, Some(WEBHOOK_KEY), Some(EMAIL_KEY))
        .await
        .unwrap();
    let suffix = Uuid::new_v4().simple().to_string();
    let tenant = TenantId::new();
    store
        .create_tenant_with_state(
            tenant,
            &format!("email-messages-{suffix}"),
            TenantState::Active,
        )
        .await
        .unwrap();
    let key = generate_api_key("sapk_");
    store
        .create_tenant_admin_key(
            tenant,
            ApiKeyId::new(),
            &hash_credential(&key),
            &["contacts:manage".into(), "messages:send".into()],
            None,
        )
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("sap-email-messages-{suffix}"));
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
        scheduling: Default::default(),
        email: Some(runtime(messages.clone())),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server =
        tokio::spawn(async move { axum::serve(listener, api::router(state)).await.unwrap() });
    TestServer {
        store,
        client: reqwest::Client::new(),
        base: format!("http://{address}"),
        server,
        root,
        tenant,
        key,
        messages,
    }
}

fn address(label: &str) -> String {
    format!("{label}-{}@example.test", Uuid::new_v4().simple())
}

async fn latest_outbox_body(store: &Store, tenant: TenantId, message_type: &str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT text_body FROM email_outbox \
         WHERE tenant_id = $1 AND message_type = $2 \
         ORDER BY created_at DESC, id DESC LIMIT 1",
    )
    .bind(tenant.0)
    .bind(message_type)
    .fetch_optional(store.pool())
    .await
    .unwrap()
}

async fn outbox_count(store: &Store, tenant: TenantId, message_type: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM email_outbox WHERE tenant_id = $1 AND message_type = $2",
    )
    .bind(tenant.0)
    .bind(message_type)
    .fetch_one(store.pool())
    .await
    .unwrap()
}

fn token_from_body(body: &str) -> String {
    let start = body
        .find("token=")
        .unwrap_or_else(|| panic!("no token in body: {body}"))
        + "token=".len();
    body[start..]
        .chars()
        .take_while(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.' | '~')
        })
        .collect()
}

async fn create_contact(server: &TestServer, purpose: &str, address: &str) -> Value {
    let response = server
        .client
        .post(format!("{}/v1/contacts", server.base))
        .bearer_auth(&server.key)
        .json(&json!({"purpose": purpose, "address": address}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 201);
    response.json().await.unwrap()
}

#[tokio::test]
async fn contacts_verification_links_are_single_use_hashed_expiring_and_use_configured_links() {
    let _guard = TEST_LOCK.lock().await;
    let mut messages = config();
    messages.verification_resend_seconds = 0;
    messages.verification_resend_limit = 2;
    let server = setup(messages).await;
    let contact_address = address("verify");

    let created: Value = server
        .client
        .post(format!("{}/v1/contacts", server.base))
        .bearer_auth(&server.key)
        .header("host", "evil.example")
        .json(&json!({"purpose": "security", "address": contact_address}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let contact_id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["verified"], false);
    assert_eq!(created["address"], contact_address);

    let list: Value = server
        .client
        .get(format!("{}/v1/contacts", server.base))
        .bearer_auth(&server.key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["items"].as_array().unwrap().len(), 1);

    let body = latest_outbox_body(&server.store, server.tenant, "verify_email")
        .await
        .unwrap();
    assert!(body.contains(&format!("{PANEL_URL}/verify-email?token=")));
    assert!(!body.contains("evil.example"));
    let raw_token = token_from_body(&body);
    let stored: (String, Option<Uuid>) = sqlx::query_as(
        "SELECT token_hash, contact_id FROM email_verification_tokens \
         WHERE tenant_id = $1 AND contact_id = $2",
    )
    .bind(server.tenant.0)
    .bind(contact_id.parse::<Uuid>().unwrap())
    .fetch_one(server.store.pool())
    .await
    .unwrap();
    assert_eq!(stored.0.len(), 64);
    assert_ne!(stored.0, raw_token);
    assert_eq!(stored.0, hash_email_token(&raw_token));
    assert_eq!(stored.1, contact_id.parse::<Uuid>().ok());

    let confirmed = server
        .client
        .post(format!("{}/v1/email/verifications/confirm", server.base))
        .json(&json!({"token": raw_token}))
        .send()
        .await
        .unwrap();
    assert_eq!(confirmed.status(), 200);
    let confirmed: Value = confirmed.json().await.unwrap();
    assert_eq!(confirmed["verified"], true);
    assert_eq!(confirmed["purpose"], "contact");
    assert_eq!(confirmed["contact_id"], contact_id);

    let replay = server
        .client
        .post(format!("{}/v1/email/verifications/confirm", server.base))
        .json(&json!({"token": raw_token}))
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), 400);

    // Expired links fail without verifying the contact.
    let expired_address = address("expired");
    let expired = create_contact(&server, "billing", &expired_address).await;
    let expired_id = expired["id"].as_str().unwrap().to_owned();
    let expired_body = latest_outbox_body(&server.store, server.tenant, "verify_email")
        .await
        .unwrap();
    let expired_token = token_from_body(&expired_body);
    sqlx::query(
        "UPDATE email_verification_tokens SET expires_at = now() - interval '1 second' \
         WHERE contact_id = $1",
    )
    .bind(expired_id.parse::<Uuid>().unwrap())
    .execute(server.store.pool())
    .await
    .unwrap();
    let expired_response = server
        .client
        .post(format!("{}/v1/email/verifications/confirm", server.base))
        .json(&json!({"token": expired_token}))
        .send()
        .await
        .unwrap();
    assert_eq!(expired_response.status(), 400);
    let still_unverified: Option<String> =
        sqlx::query_scalar("SELECT verified_at::text FROM email_contacts WHERE id = $1")
            .bind(expired_id.parse::<Uuid>().unwrap())
            .fetch_one(server.store.pool())
            .await
            .unwrap();
    assert!(still_unverified.is_none());

    // Resends are limited per contact and hour.
    let first_resend = server
        .client
        .post(format!("{}/v1/contacts/{expired_id}/verify", server.base))
        .bearer_auth(&server.key)
        .send()
        .await
        .unwrap();
    assert_eq!(first_resend.status(), 202);
    let limited_resend = server
        .client
        .post(format!("{}/v1/contacts/{expired_id}/verify", server.base))
        .bearer_auth(&server.key)
        .send()
        .await
        .unwrap();
    assert_eq!(limited_resend.status(), 429);

    // Delete works and removes the contact.
    let deleted = server
        .client
        .delete(format!("{}/v1/contacts/{expired_id}", server.base))
        .bearer_auth(&server.key)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), 200);
    server.cleanup().await;
}

#[tokio::test]
async fn unverified_contacts_receive_only_verification_and_optional_messages_unsubscribe() {
    let _guard = TEST_LOCK.lock().await;
    let server = setup(config()).await;
    let billing = address("billing");
    let created = create_contact(&server, "billing", &billing).await;
    let contact_id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(
        outbox_count(&server.store, server.tenant, "verify_email").await,
        1
    );

    let budget = sap_server::email_messages::send_budget_alert(
        &server.store,
        &server.messages,
        server.tenant,
        80,
    )
    .await
    .unwrap();
    assert!(budget.is_empty());
    assert_eq!(
        outbox_count(&server.store, server.tenant, "budget_alert").await,
        0
    );

    let body = latest_outbox_body(&server.store, server.tenant, "verify_email")
        .await
        .unwrap();
    let verify_token = token_from_body(&body);
    let confirmed = server
        .client
        .post(format!("{}/v1/email/verifications/confirm", server.base))
        .json(&json!({"token": verify_token}))
        .send()
        .await
        .unwrap();
    assert_eq!(confirmed.status(), 200);

    let sent = sap_server::email_messages::send_budget_alert(
        &server.store,
        &server.messages,
        server.tenant,
        80,
    )
    .await
    .unwrap();
    assert_eq!(sent.len(), 1);
    let body = latest_outbox_body(&server.store, server.tenant, "budget_alert")
        .await
        .unwrap();
    assert!(body.contains(&format!("{PANEL_URL}/unsubscribe?token=")));
    assert!(body.contains("80%"));
    let unsubscribe_token = token_from_body(&body);
    let applied = server
        .client
        .post(format!("{}/v1/email/unsubscribe", server.base))
        .json(&json!({"token": unsubscribe_token}))
        .send()
        .await
        .unwrap();
    assert_eq!(applied.status(), 200);
    let applied: Value = applied.json().await.unwrap();
    assert_eq!(applied["unsubscribed"], true);

    let budget = sap_server::email_messages::send_budget_alert(
        &server.store,
        &server.messages,
        server.tenant,
        80,
    )
    .await
    .unwrap();
    assert!(budget.is_empty());
    assert_eq!(
        outbox_count(&server.store, server.tenant, "budget_alert").await,
        1
    );

    // Non-optional spend-limit notices ignore the optional opt-out.
    let spend = sap_server::email_messages::send_spend_limit_reached(
        &server.store,
        &server.messages,
        server.tenant,
    )
    .await
    .unwrap();
    assert_eq!(spend.len(), 1);
    assert_eq!(
        outbox_count(&server.store, server.tenant, "spend_limit_reached").await,
        1
    );
    let body = latest_outbox_body(&server.store, server.tenant, "spend_limit_reached")
        .await
        .unwrap();
    assert!(!body.contains("/unsubscribe"));

    let preferences: Value = server
        .client
        .get(format!(
            "{}/v1/contacts/{contact_id}/preferences",
            server.base
        ))
        .bearer_auth(&server.key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(preferences["budget_alert"], false);
    assert_eq!(preferences["credential_created"], true);

    let updated: Value = server
        .client
        .put(format!(
            "{}/v1/contacts/{contact_id}/preferences",
            server.base
        ))
        .bearer_auth(&server.key)
        .json(&json!({"budget_alert": true, "credential_created": false}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated["budget_alert"], true);
    assert_eq!(updated["credential_created"], false);

    let sent = sap_server::email_messages::send_budget_alert(
        &server.store,
        &server.messages,
        server.tenant,
        90,
    )
    .await
    .unwrap();
    assert_eq!(sent.len(), 1);
    server.cleanup().await;
}

#[tokio::test]
async fn panel_endpoint_allowlist_privacy_auth_and_unverified_contacts_do_not_leak() {
    let _guard = TEST_LOCK.lock().await;
    let server = setup(config()).await;
    let admin = sap_server::admin::bootstrap_sysadmin(&server.store)
        .await
        .unwrap();
    let app: Value = server
        .client
        .post(format!("{}/v1/admin/apps", server.base))
        .bearer_auth(&admin)
        .json(&json!({"tenant_id": server.tenant.0.to_string(), "name": "email-test-app"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let app_id = app["id"].as_str().unwrap();
    let app_key: Value = server
        .client
        .post(format!("{}/v1/admin/apps/{app_id}/keys", server.base))
        .bearer_auth(&admin)
        .json(&json!({"role": "member", "scopes": ["jobs:read"]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let app_key = app_key["key"].as_str().unwrap().to_owned();
    let oauth_client: Value = server
        .client
        .post(format!("{}/v1/admin/oauth-clients", server.base))
        .bearer_auth(&admin)
        .json(&json!({
            "app_id": app_id,
            "name": "email-oauth-client",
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
    let oauth_client_id = oauth_client["client"]["id"].as_str().unwrap().to_owned();
    let oauth_secret = oauth_client["secret"].as_str().unwrap().to_owned();
    let token_body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs([("grant_type", "client_credentials")])
        .finish();
    let oauth_response = server
        .client
        .post(format!("{}/oauth/token", server.base))
        .basic_auth(&oauth_client_id, Some(&oauth_secret))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(token_body)
        .send()
        .await
        .unwrap();
    assert_eq!(oauth_response.status(), 200);
    let oauth_token = oauth_response.json::<Value>().await.unwrap()["access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let contacts_only = generate_api_key("sapk_");
    server
        .store
        .create_tenant_admin_key(
            server.tenant,
            ApiKeyId::new(),
            &hash_credential(&contacts_only),
            &["contacts:manage".into()],
            None,
        )
        .await
        .unwrap();

    let panel_body = json!({
        "message_type": "team_invite",
        "recipient": address("team"),
        "token": "invite-token"
    });
    for rejected_key in [&app_key, &contacts_only, &admin, &oauth_token] {
        let response = server
            .client
            .post(format!("{}/v1/email/messages", server.base))
            .bearer_auth(rejected_key)
            .json(&panel_body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403);
    }

    let not_allowed = server
        .client
        .post(format!("{}/v1/email/messages", server.base))
        .bearer_auth(&server.key)
        .json(&json!({
            "message_type": "budget_alert",
            "recipient": address("budget")
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(not_allowed.status(), 400);

    for extra_field in [
        "text",
        "subject",
        "recording_title",
        "speaker_name",
        "user_ref",
        "credential",
    ] {
        let mut body = panel_body.clone();
        body[extra_field] = json!("free-form-value");
        let response = server
            .client
            .post(format!("{}/v1/email/messages", server.base))
            .bearer_auth(&server.key)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert!(
            matches!(response.status().as_u16(), 400 | 422),
            "extra field {extra_field} must be rejected"
        );
    }

    let invited = address("invited");
    let response = server
        .client
        .post(format!("{}/v1/email/messages", server.base))
        .bearer_auth(&server.key)
        .header("host", "evil.example")
        .json(&json!({
            "message_type": "team_invite",
            "recipient": invited,
            "token": "invite-token"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 202);
    let body = response.json::<Value>().await.unwrap();
    assert_eq!(body, json!({"accepted": true, "expires_in_seconds": null}));
    let sent = latest_outbox_body(&server.store, server.tenant, "team_invite")
        .await
        .unwrap();
    assert!(sent.contains(&format!("{PANEL_URL}/team/invites?token=invite-token")));
    assert!(!sent.contains("evil.example"));

    // Panel verification tokens are stored hashed, single-use, and expire.
    let verify_address = address("panel-verify");
    let response = server
        .client
        .post(format!("{}/v1/email/messages", server.base))
        .bearer_auth(&server.key)
        .json(&json!({
            "message_type": "verify_email",
            "recipient": verify_address
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 202);
    let verify_body = latest_outbox_body(&server.store, server.tenant, "verify_email")
        .await
        .unwrap();
    let verify_token = token_from_body(&verify_body);
    let stored: String = sqlx::query_scalar(
        "SELECT token_hash FROM email_verification_tokens \
         WHERE tenant_id = $1 AND address_hash = $2 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(server.tenant.0)
    .bind(server.store.email_address_hash(&verify_address).unwrap())
    .fetch_one(server.store.pool())
    .await
    .unwrap();
    assert_eq!(stored, hash_email_token(&verify_token));
    let confirm = server
        .client
        .post(format!("{}/v1/email/verifications/confirm", server.base))
        .json(&json!({"token": verify_token}))
        .send()
        .await
        .unwrap();
    assert_eq!(confirm.status(), 200);
    let confirm: Value = confirm.json().await.unwrap();
    assert_eq!(confirm["purpose"], "signup");
    let replay = server
        .client
        .post(format!("{}/v1/email/verifications/confirm", server.base))
        .json(&json!({"token": verify_token}))
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), 400);

    // Known unverified contacts and unknown addresses get the same response.
    let unverified_address = address("unverified");
    create_contact(&server, "general", &unverified_address).await;
    let unknown_address = address("unknown");
    let first = server
        .client
        .post(format!("{}/v1/email/messages", server.base))
        .bearer_auth(&server.key)
        .json(&json!({
            "message_type": "team_invite",
            "recipient": unverified_address
        }))
        .send()
        .await
        .unwrap();
    let second = server
        .client
        .post(format!("{}/v1/email/messages", server.base))
        .bearer_auth(&server.key)
        .json(&json!({
            "message_type": "team_invite",
            "recipient": unknown_address
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), second.status());
    assert_eq!(first.status(), 202);
    assert_eq!(
        first.json::<Value>().await.unwrap(),
        second.json::<Value>().await.unwrap()
    );
    let unverified_hash = server
        .store
        .email_address_hash(&unverified_address)
        .unwrap();
    let unverified_team_mail: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM email_outbox \
         WHERE tenant_id = $1 AND message_type = 'team_invite' AND recipient_hash = $2",
    )
    .bind(server.tenant.0)
    .bind(&unverified_hash)
    .fetch_one(server.store.pool())
    .await
    .unwrap();
    assert_eq!(unverified_team_mail, 0);
    let verify_body = latest_outbox_body(&server.store, server.tenant, "verify_email")
        .await
        .unwrap();
    let unverified_token = token_from_body(&verify_body);
    let confirm = server
        .client
        .post(format!("{}/v1/email/verifications/confirm", server.base))
        .json(&json!({"token": unverified_token}))
        .send()
        .await
        .unwrap();
    assert_eq!(confirm.status(), 200);
    let response = server
        .client
        .post(format!("{}/v1/email/messages", server.base))
        .bearer_auth(&server.key)
        .json(&json!({
            "message_type": "team_invite",
            "recipient": unverified_address
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 202);
    let unverified_team_mail: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM email_outbox \
         WHERE tenant_id = $1 AND message_type = 'team_invite' AND recipient_hash = $2",
    )
    .bind(server.tenant.0)
    .bind(&unverified_hash)
    .fetch_one(server.store.pool())
    .await
    .unwrap();
    assert_eq!(unverified_team_mail, 1);
    server.cleanup().await;
}

#[tokio::test]
async fn panel_and_address_rate_limits_stop_flooding() {
    let _guard = TEST_LOCK.lock().await;
    let mut messages = config();
    messages.address_hourly_limit = 2;
    messages.tenant_hourly_limit = 3;
    let server = setup(messages).await;

    let flooded = address("flood");
    for attempt in 0..2 {
        let response = server
            .client
            .post(format!("{}/v1/email/messages", server.base))
            .bearer_auth(&server.key)
            .json(&json!({"message_type": "team_invite", "recipient": flooded}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 202, "attempt {attempt}");
    }
    let limited = server
        .client
        .post(format!("{}/v1/email/messages", server.base))
        .bearer_auth(&server.key)
        .json(&json!({"message_type": "team_invite", "recipient": flooded}))
        .send()
        .await
        .unwrap();
    assert_eq!(limited.status(), 429);

    // A fresh tenant gets its own per-tenant hourly budget.
    let other_tenant = TenantId::new();
    server
        .store
        .create_tenant_with_state(
            other_tenant,
            &format!("email-messages-rate-{}", Uuid::new_v4().simple()),
            TenantState::Active,
        )
        .await
        .unwrap();
    let other_key = generate_api_key("sapk_");
    server
        .store
        .create_tenant_admin_key(
            other_tenant,
            ApiKeyId::new(),
            &hash_credential(&other_key),
            &["messages:send".into()],
            None,
        )
        .await
        .unwrap();
    for attempt in 0..3 {
        let response = server
            .client
            .post(format!("{}/v1/email/messages", server.base))
            .bearer_auth(&other_key)
            .json(&json!({"message_type": "team_invite", "recipient": address("other")}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 202, "attempt {attempt}");
    }
    let tenant_limited = server
        .client
        .post(format!("{}/v1/email/messages", server.base))
        .bearer_auth(&other_key)
        .json(&json!({"message_type": "team_invite", "recipient": address("other")}))
        .send()
        .await
        .unwrap();
    assert_eq!(tenant_limited.status(), 429);
    server.cleanup().await;
}

#[tokio::test]
async fn tenant_lifecycle_and_credential_hooks_enqueue_fixed_messages() {
    let _guard = TEST_LOCK.lock().await;
    let server = setup(config()).await;
    for purpose in ["general", "security"] {
        let contact = create_contact(&server, purpose, &address(purpose)).await;
        assert_eq!(contact["verified"], false);
        let body = latest_outbox_body(&server.store, server.tenant, "verify_email")
            .await
            .unwrap();
        let token = token_from_body(&body);
        let confirmed = server
            .client
            .post(format!("{}/v1/email/verifications/confirm", server.base))
            .json(&json!({"token": token}))
            .send()
            .await
            .unwrap();
        assert_eq!(confirmed.status(), 200);
    }
    let admin = sap_server::admin::bootstrap_sysadmin(&server.store)
        .await
        .unwrap();
    let app: Value = server
        .client
        .post(format!("{}/v1/admin/apps", server.base))
        .bearer_auth(&admin)
        .json(&json!({"tenant_id": server.tenant.0.to_string(), "name": "hook-app"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let app_id = app["id"].as_str().unwrap();
    let key = server
        .client
        .post(format!("{}/v1/admin/apps/{app_id}/keys", server.base))
        .bearer_auth(&admin)
        .json(&json!({"role": "member", "scopes": ["jobs:read"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(key.status(), 200);
    assert_eq!(
        outbox_count(&server.store, server.tenant, "credential_created").await,
        1
    );

    let suspended = server
        .client
        .post(format!(
            "{}/v1/admin/tenants/{}/suspend",
            server.base, server.tenant.0
        ))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap();
    assert_eq!(suspended.status(), 200);
    assert_eq!(
        outbox_count(&server.store, server.tenant, "tenant_suspended").await,
        1
    );

    let deleted = server
        .client
        .delete(format!(
            "{}/v1/admin/tenants/{}",
            server.base, server.tenant.0
        ))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), 200);
    assert_eq!(
        outbox_count(&server.store, server.tenant, "tenant_deleting").await,
        1
    );
    let remains: i64 =
        sqlx::query_scalar("SELECT count(*) FROM email_contacts WHERE tenant_id = $1")
            .bind(server.tenant.0)
            .fetch_one(server.store.pool())
            .await
            .unwrap();
    assert_eq!(remains, 0);
    server.cleanup().await;
}

#[tokio::test]
async fn admin_alerts_and_direct_message_seams_use_fixed_templates() {
    let _guard = TEST_LOCK.lock().await;
    let server = setup(config()).await;
    let sent =
        sap_server::email_messages::send_admin_signup_waiting(&server.store, &server.messages)
            .await
            .unwrap();
    assert_eq!(sent.len(), 1);
    let body = sqlx::query_scalar::<_, String>(
        "SELECT text_body FROM email_outbox \
         WHERE tenant_id IS NULL AND message_type = 'admin_signup_waiting' \
         ORDER BY created_at DESC, id DESC LIMIT 1",
    )
    .fetch_one(server.store.pool())
    .await
    .unwrap();
    assert!(body.contains(&format!("{ADMIN_URL}/tenants")));
    let unsubscribe_token = token_from_body(&body);
    server
        .client
        .post(format!("{}/v1/email/unsubscribe", server.base))
        .json(&json!({"token": unsubscribe_token}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let suppressed =
        sap_server::email_messages::send_admin_signup_waiting(&server.store, &server.messages)
            .await
            .unwrap();
    assert!(suppressed.is_empty());
    let failing =
        sap_server::email_messages::send_admin_email_failing(&server.store, &server.messages)
            .await
            .unwrap();
    assert_eq!(failing.len(), 1);

    let invited = address("tenant-invite");
    let tenant_addr = address("team-invite");
    let approved = address("approved");
    let rejected = address("rejected");
    sap_server::email_messages::send_tenant_invite(
        &server.store,
        &server.messages,
        server.tenant,
        &invited,
        Some("invite"),
    )
    .await
    .unwrap();
    sap_server::email_messages::send_team_invite(
        &server.store,
        &server.messages,
        server.tenant,
        &tenant_addr,
        Some("team"),
    )
    .await
    .unwrap();
    sap_server::email_messages::send_signup_approved(
        &server.store,
        &server.messages,
        Some(server.tenant),
        &approved,
        None,
    )
    .await
    .unwrap();
    sap_server::email_messages::send_signup_rejected(
        &server.store,
        &server.messages,
        None,
        &rejected,
        None,
    )
    .await
    .unwrap();
    for message_type in [
        "tenant_invite",
        "team_invite",
        "signup_approved",
        "signup_rejected",
    ] {
        assert_eq!(
            outbox_count(&server.store, server.tenant, message_type).await
                + i64::from(message_type == "signup_rejected"),
            1,
            "missing {message_type}"
        );
    }
    let body = latest_outbox_body(&server.store, server.tenant, "tenant_invite")
        .await
        .unwrap();
    assert!(body.contains(&format!("{PANEL_URL}/sign-up?token=invite")));

    // Preview and catalogue privacy: no transcript, recording, speaker, user or patient fields.
    let preview =
        catalog::preview_email(EmailMessageKind::CredentialCreated, &server.messages).unwrap();
    for forbidden in ["transcript", "recording", "speaker", "user_ref", "patient"] {
        assert!(
            !preview.text_body.to_ascii_lowercase().contains(forbidden),
            "preview leaked {forbidden}"
        );
        assert!(
            !preview.html_body.to_ascii_lowercase().contains(forbidden),
            "preview leaked {forbidden}"
        );
    }
    server.cleanup().await;
}
