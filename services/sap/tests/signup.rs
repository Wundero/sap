use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use axum::Json;
use axum::routing::post;
use rust_decimal::Decimal;
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{ApiKeyId, TenantId, TenantState};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, hash_credential};
use sap_server::config::SignupMode;
use sap_server::email::catalog::EmailBranding;
use sap_server::email::{
    EmailBackend, EmailBackendConfig, EmailConfig, EmailError, EmailMessagesConfig, EmailRuntime,
    OutboundEmail, SecretSource, SendReceipt, SmtpConfig, SmtpTlsMode,
};
use sap_server::settings::{SettingsRuntime, base_document_from_state};
use sap_store::Store;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use uuid::Uuid;

const EMAIL_KEY: [u8; 32] = [9; 32];
const WEBHOOK_KEY: [u8; 32] = [7; 32];
const PANEL_URL: &str = "https://panel.example.test";
const ADMIN_URL: &str = "https://admin.example.test";

static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn db_url() -> String {
    std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_signup_test".into())
}

fn email_messages(admin_address: &str) -> EmailMessagesConfig {
    EmailMessagesConfig {
        branding: EmailBranding {
            name: "Example SAP".into(),
            logo_url: None,
            primary_color: "#112233".into(),
            background_color: "#f0f1f2".into(),
            text_color: "#202020".into(),
        },
        panel_url: Some(PANEL_URL.into()),
        admin_url: Some(ADMIN_URL.into()),
        support_url: None,
        admin_addresses: vec![admin_address.to_owned()],
        address_hourly_limit: 100,
        tenant_hourly_limit: 100,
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
    admin_key: String,
    admin_address: String,
    suffix: String,
    _lock: sqlx::pool::PoolConnection<sqlx::Postgres>,
}

impl TestServer {
    async fn cleanup(self) {
        self.server.abort();
        let _ = tokio::fs::remove_dir_all(self.root).await;
    }

    fn org(&self, base: &str) -> String {
        format!("{base}-{}", self.suffix)
    }

    async fn admin(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> reqwest::Response {
        let mut request = self
            .client
            .request(method, format!("{}{}", self.base, path))
            .bearer_auth(&self.admin_key);
        if let Some(body) = body {
            request = request.json(&body);
        }
        request.send().await.unwrap()
    }

    async fn create_invite(&self, email: &str, extra: Value) -> Value {
        let mut body = json!({"email": email});
        if let (Some(body_map), Some(extra_map)) = (body.as_object_mut(), extra.as_object()) {
            for (key, value) in extra_map {
                body_map.insert(key.clone(), value.clone());
            }
        }
        let response = self
            .admin(
                reqwest::Method::POST,
                "/v1/admin/tenant-invites",
                Some(body),
            )
            .await;
        assert_eq!(response.status(), 200);
        response.json().await.unwrap()
    }

    async fn signup(&self, name: &str, email: &str, invite: Option<&str>) -> reqwest::Response {
        let mut body = json!({"tenant_name": name, "email": email});
        if let Some(token) = invite {
            body["invite_token"] = json!(token);
        }
        self.client
            .post(format!("{}/v1/signup", self.base))
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    async fn recover(&self, email: &str) -> reqwest::Response {
        self.client
            .post(format!("{}/v1/signup/recover", self.base))
            .json(&json!({"email": email}))
            .send()
            .await
            .unwrap()
    }

    async fn confirm(&self, token: &str) -> reqwest::Response {
        self.client
            .post(format!("{}/v1/email/verifications/confirm", self.base))
            .json(&json!({"token": token}))
            .send()
            .await
            .unwrap()
    }

    async fn latest_body(&self, email: &str, message_type: &str) -> Option<String> {
        let hash = self.store.email_address_hash(email).unwrap();
        sqlx::query_scalar(
            "SELECT text_body FROM email_outbox \
             WHERE recipient_hash = $1 AND message_type = $2 \
             ORDER BY created_at DESC, id DESC LIMIT 1",
        )
        .bind(hash)
        .bind(message_type)
        .fetch_optional(self.store.pool())
        .await
        .unwrap()
    }

    async fn verify_token(&self, email: &str) -> String {
        let body = self
            .latest_body(email, "verify_email")
            .await
            .unwrap_or_else(|| panic!("no verification email for {email}"));
        token_from_body(&body)
    }

    async fn signup_and_confirm(&self, name: &str, email: &str, invite: Option<&str>) -> Value {
        let response = self.signup(name, email, invite).await;
        assert_eq!(response.status(), 202);
        let token = self.verify_token(email).await;
        let response = self.confirm(&token).await;
        assert_eq!(response.status(), 200);
        response.json().await.unwrap()
    }
}

fn address(label: &str) -> String {
    format!("{label}-{}@example.test", Uuid::new_v4().simple())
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

async fn setup(mode: SignupMode, tweak: impl FnOnce(&mut Value)) -> TestServer {
    let url = db_url();
    let store = Store::connect_with_keys(&url, Some(WEBHOOK_KEY), Some(EMAIL_KEY))
        .await
        .unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424291)")
        .execute(&mut *db_lock)
        .await
        .unwrap();
    sqlx::query(
        "TRUNCATE signup_requests, tenant_invites, signup_rate_limits, \
                  email_outbox, admin_audit, settings_versions, settings_node_status, \
                  settings_node_alerts RESTART IDENTITY CASCADE",
    )
    .execute(&mut *db_lock)
    .await
    .unwrap();
    let suffix = Uuid::new_v4().simple().to_string();
    let admin_address = format!("ops-{suffix}@example.test");
    let root = std::env::temp_dir().join(format!("sap-signup-test-{suffix}"));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let mut state = api::AppState {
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
        email: Some(runtime(email_messages(&admin_address))),
    };
    let mut base = base_document_from_state(&state).await;
    base["signup.mode"] = json!(mode.as_str());
    tweak(&mut base);
    state.settings = SettingsRuntime::new("signup-test-node", "api", base, Vec::new(), None);
    let admin_key = sap_server::admin::bootstrap_sysadmin(&store).await.unwrap();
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
        admin_key,
        admin_address,
        suffix,
        _lock: db_lock,
    }
}

#[tokio::test]
async fn invite_signup_presets_bounds_show_once_recovery_and_privacy() {
    let _guard = TEST_LOCK.lock().await;
    let server = setup(SignupMode::Invite, |_| {}).await;
    let email = address("invitee");
    let wrong_email = address("wrong");
    let invite = server
        .create_invite(
            &email,
            json!({
                "limits": {"concurrent_jobs": 3, "processed_audio_seconds_month": 120},
                "spend_limit_usd": "5.50",
                "markup_bps": 1250,
                "compliance_level": "private"
            }),
        )
        .await;
    let invite_id = invite["invite"]["id"].as_str().unwrap().to_owned();
    let invite_token = invite["token"].as_str().unwrap().to_owned();
    assert_eq!(invite["invite"]["status"], "active");

    // Bounds validation for admin invite presets and expiry.
    for body in [
        json!({"email": address("bounds"), "expires_in_seconds": 1}),
        json!({"email": address("bounds"), "expires_in_seconds": 999_999_999}),
        json!({"email": address("bounds"), "limits": {"bogus_dimension": 1}}),
        json!({"email": address("bounds"), "limits": {"concurrent_jobs": -2}}),
        json!({"email": address("bounds"), "markup_bps": -1}),
        json!({"email": address("bounds"), "markup_bps": 100_001}),
        json!({"email": address("bounds"), "compliance_level": "secret"}),
        json!({"email": "invalid"}),
    ] {
        let response = server
            .admin(
                reqwest::Method::POST,
                "/v1/admin/tenant-invites",
                Some(body),
            )
            .await;
        assert_eq!(response.status(), 400);
    }

    // Admin list never exposes the invited address or token.
    let list = server
        .admin(reqwest::Method::GET, "/v1/admin/tenant-invites", None)
        .await
        .json::<Value>()
        .await
        .unwrap();
    let list_text = list.to_string();
    assert!(!list_text.contains(&email));
    assert!(!list_text.contains(&invite_token));
    assert_eq!(list["invites"][0]["id"], invite_id);

    // Invalid invite, wrong email, valid invite, and duplicate all return the same response.
    let invalid = server
        .signup("Probe", &wrong_email, Some("not-a-real-invite-token"))
        .await;
    let invalid_body: Value = invalid.json().await.unwrap();
    assert_eq!(invalid_body, json!({"accepted": true}));
    assert!(
        server
            .latest_body(&wrong_email, "verify_email")
            .await
            .is_none()
    );

    let wrong = server
        .signup("Wrong", &wrong_email, Some(&invite_token))
        .await;
    assert_eq!(wrong.status(), 202);
    let wrong_body: Value = wrong.json().await.unwrap();
    assert_eq!(wrong_body, invalid_body);
    assert!(
        server
            .latest_body(&wrong_email, "verify_email")
            .await
            .is_none()
    );

    let invited_name = server.org("Invited Org");
    let valid = server
        .signup(&invited_name, &email, Some(&invite_token))
        .await;
    assert_eq!(valid.status(), 202);
    assert_eq!(valid.json::<Value>().await.unwrap(), invalid_body);
    let duplicate = server
        .signup(&invited_name, &email, Some(&invite_token))
        .await;
    assert_eq!(duplicate.status(), 202);
    assert_eq!(duplicate.json::<Value>().await.unwrap(), invalid_body);

    let verify_token = server.verify_token(&email).await;
    assert_ne!(verify_token, invite_token);
    let confirmed = server.confirm(&verify_token).await;
    assert_eq!(confirmed.status(), 200);
    let confirmed: Value = confirmed.json().await.unwrap();
    assert_eq!(confirmed["verified"], true);
    assert_eq!(confirmed["purpose"], "signup");
    assert_eq!(confirmed["signup_status"], "active");
    let credential = &confirmed["credential"];
    let tenant_id = TenantId(credential["tenant_id"].as_str().unwrap().parse().unwrap());
    let key = credential["key"].as_str().unwrap().to_owned();
    let key_id = ApiKeyId(credential["id"].as_str().unwrap().parse().unwrap());
    assert!(key.starts_with("sapk_"));
    assert!(
        credential["scopes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|scope| scope == "apps:manage")
    );
    assert!(
        credential["scopes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|scope| scope == "audio:write")
    );
    let tenant = server.store.get_tenant(tenant_id).await.unwrap().unwrap();
    assert_eq!(tenant.state, TenantState::Active);
    assert_eq!(tenant.name, invited_name);

    // Presets were applied.
    let limits: HashMap<String, i64> = sqlx::query_as::<_, (String, i64)>(
        "SELECT dimension, limit_value FROM quota_policies \
         WHERE tenant_id = $1 AND scope_kind = 'tenant'",
    )
    .bind(tenant_id.0)
    .fetch_all(server.store.pool())
    .await
    .unwrap()
    .into_iter()
    .collect();
    assert_eq!(limits.get("concurrent_jobs"), Some(&3));
    assert_eq!(limits.get("processed_audio_seconds_month"), Some(&120));
    let status = server.store.tenant_spend_status(tenant_id).await.unwrap();
    assert_eq!(status.record.admin_limit_usd, Some(Decimal::new(550, 2)));
    assert_eq!(
        server
            .store
            .tenant_markup_at(tenant_id, None)
            .await
            .unwrap(),
        Decimal::new(125, 1)
    );
    let override_record = server
        .store
        .get_tenant_setting_override(tenant_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(override_record.markup_bps, Some(1250));
    assert_eq!(override_record.compliance_level.as_deref(), Some("private"));

    // Secret hash only, and audit/outbox never contain the credential.
    let stored_hash: Vec<u8> = sqlx::query_scalar("SELECT secret_hash FROM api_keys WHERE id = $1")
        .bind(key_id.0)
        .fetch_one(server.store.pool())
        .await
        .unwrap();
    assert_eq!(stored_hash, hash_credential(&key));
    let audit_text: String =
        sqlx::query_scalar("SELECT COALESCE(string_agg(details::text, ' '), '') FROM admin_audit")
            .fetch_one(server.store.pool())
            .await
            .unwrap();
    assert!(!audit_text.contains(&email));
    assert!(!audit_text.contains(&key));
    assert!(!audit_text.contains(&invite_token));
    let outbox_text: String =
        sqlx::query_scalar("SELECT COALESCE(string_agg(text_body, ' '), '') FROM email_outbox")
            .fetch_one(server.store.pool())
            .await
            .unwrap();
    assert!(!outbox_text.contains(&key));
    assert!(!outbox_text.contains(&email));

    // Invite is single use and the verification token cannot be replayed.
    let replay = server.confirm(&verify_token).await;
    assert_eq!(replay.status(), 400);
    let reused = server
        .signup("Again", &address("reuse"), Some(&invite_token))
        .await;
    assert_eq!(reused.status(), 202);
    assert!(
        server
            .latest_body(&address("reuse"), "verify_email")
            .await
            .is_none()
    );

    // Lost response recovery re-verifies email and issues a fresh credential.
    let recover = server.recover(&email).await;
    assert_eq!(recover.status(), 202);
    assert_eq!(recover.json::<Value>().await.unwrap(), invalid_body);
    let recover_token = server.verify_token(&email).await;
    assert_ne!(recover_token, verify_token);
    let recovered = server.confirm(&recover_token).await;
    assert_eq!(recovered.status(), 200);
    let recovered: Value = recovered.json().await.unwrap();
    assert_eq!(recovered["signup_status"], "active");
    let fresh_key = recovered["credential"]["key"].as_str().unwrap();
    assert_ne!(fresh_key, key);
    let limits_response = server
        .client
        .get(format!("{}/v1/limits", server.base))
        .bearer_auth(fresh_key)
        .send()
        .await
        .unwrap();
    assert_eq!(limits_response.status(), 200);

    // Revoked and expired invites are accepted indistinctly and send no email.
    let revoked_email = address("revoked");
    let revoked = server.create_invite(&revoked_email, json!({})).await;
    let revoked_id = revoked["invite"]["id"].as_str().unwrap();
    let revoke_response = server
        .admin(
            reqwest::Method::DELETE,
            &format!("/v1/admin/tenant-invites/{revoked_id}"),
            None,
        )
        .await;
    assert_eq!(revoke_response.status(), 200);
    let revoked_signup = server
        .signup(
            "Revoked",
            &revoked_email,
            Some(revoked["token"].as_str().unwrap()),
        )
        .await;
    assert_eq!(revoked_signup.status(), 202);
    assert_eq!(revoked_signup.json::<Value>().await.unwrap(), invalid_body);
    assert!(
        server
            .latest_body(&revoked_email, "verify_email")
            .await
            .is_none()
    );

    let expired_email = address("expired");
    let expired = server.create_invite(&expired_email, json!({})).await;
    let expired_id = expired["invite"]["id"].as_str().unwrap();
    sqlx::query("UPDATE tenant_invites SET expires_at = now() - interval '1 hour' WHERE id = $1")
        .bind(expired_id.parse::<Uuid>().unwrap())
        .execute(server.store.pool())
        .await
        .unwrap();
    let expired_signup = server
        .signup(
            "Expired",
            &expired_email,
            Some(expired["token"].as_str().unwrap()),
        )
        .await;
    assert_eq!(expired_signup.status(), 202);
    assert_eq!(expired_signup.json::<Value>().await.unwrap(), invalid_body);
    assert!(
        server
            .latest_body(&expired_email, "verify_email")
            .await
            .is_none()
    );

    // Admin audit trail records invite and signup actions without leaking secrets.
    let audit = server
        .admin(reqwest::Method::GET, "/v1/admin/audit?limit=200", None)
        .await
        .json::<Value>()
        .await
        .unwrap();
    let audit_json = audit.to_string();
    assert!(audit_json.contains("tenant_invite.create"));
    assert!(audit_json.contains("tenant_invite.revoke"));
    assert!(audit_json.contains("signup.completed"));
    assert!(audit_json.contains("signup.credential.issued"));
    assert!(!audit_json.contains(&email));
    assert!(!audit_json.contains(&key));
    assert!(!audit_json.contains(&invite_token));
    server.cleanup().await;
}

#[tokio::test]
async fn approval_mode_creates_pending_blocks_audio_notifies_and_allows_approve_or_reject() {
    let _guard = TEST_LOCK.lock().await;
    let notifications: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let collected = notifications.clone();
    let hook_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hook_addr = hook_listener.local_addr().unwrap();
    let hook_app = axum::Router::new().route(
        "/hook",
        post(move |Json(payload): Json<Value>| {
            let collected = collected.clone();
            async move {
                collected.lock().await.push(payload);
            }
        }),
    );
    let hook_server =
        tokio::spawn(async move { axum::serve(hook_listener, hook_app).await.unwrap() });
    let hook_url = format!("http://{hook_addr}/hook");
    let server = setup(SignupMode::Approval, |base| {
        base["signup.admin_webhook_url"] = json!(hook_url);
    })
    .await;

    let pending_email = address("pending");
    let pending_name = server.org("Pending Org");
    let confirmation = server
        .signup_and_confirm(&pending_name, &pending_email, None)
        .await;
    assert_eq!(confirmation["signup_status"], "pending");
    assert!(confirmation.get("credential").is_none());
    let tenant_id = TenantId(confirmation["tenant_id"].as_str().unwrap().parse().unwrap());
    let tenant = server.store.get_tenant(tenant_id).await.unwrap().unwrap();
    assert_eq!(tenant.state, TenantState::Pending);

    // Admin pending list shows name/id/time but never the email address.
    let pending_list = server
        .admin(
            reqwest::Method::GET,
            "/v1/admin/tenants?state=pending",
            None,
        )
        .await
        .json::<Value>()
        .await
        .unwrap();
    let pending_text = pending_list.to_string();
    assert!(pending_text.contains(&pending_name));
    assert!(pending_text.contains(&tenant_id.0.to_string()));
    assert!(pending_text.contains("created_at"));
    assert!(!pending_text.contains(&pending_email));
    assert!(!pending_text.contains("@example.test"));

    // Admin email and webhook notifications are queued/sent without the address.
    let admin_body = server
        .latest_body(&server.admin_address, "admin_signup_waiting")
        .await
        .unwrap();
    assert!(admin_body.contains("/tenants"));
    assert!(!admin_body.contains(&pending_email));
    let events = notifications.lock().await.clone();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["event"], "signup.pending");
    assert_eq!(events[0]["tenant_id"], tenant_id.0.to_string());
    assert!(!events[0].to_string().contains(&pending_email));

    // Pending tenants cannot process audio even with an administrator-issued key.
    let pending_key: Value = server
        .admin(
            reqwest::Method::POST,
            &format!("/v1/admin/tenants/{}/keys", tenant_id.0),
            Some(json!({"role": "tenant_admin", "scopes": []})),
        )
        .await
        .json()
        .await
        .unwrap();
    let pending_key = pending_key["key"].as_str().unwrap().to_owned();
    let upload = server
        .client
        .post(format!("{}/v1/audio?destination=local", server.base))
        .bearer_auth(&pending_key)
        .header("content-type", "audio/wav")
        .body(vec![0u8; 32])
        .send()
        .await
        .unwrap();
    assert_eq!(upload.status(), 403);

    // Reject sends a fixed rejection email and the tenant can no longer list as pending.
    let reject = server
        .admin(
            reqwest::Method::POST,
            &format!("/v1/admin/tenants/{}/reject", tenant_id.0),
            None,
        )
        .await;
    assert_eq!(reject.status(), 200);
    let rejected: Value = reject.json().await.unwrap();
    assert_eq!(rejected["state"], "rejected");
    let rejection_body = server
        .latest_body(&pending_email, "signup_rejected")
        .await
        .unwrap();
    assert!(rejection_body.contains("/sign-in"));
    let pending_after = server
        .admin(
            reqwest::Method::GET,
            "/v1/admin/tenants?state=pending",
            None,
        )
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert!(!pending_after.to_string().contains(&tenant_id.0.to_string()));
    let rejected_recover = server.recover(&pending_email).await;
    assert_eq!(rejected_recover.status(), 202);
    let rejected_signup = server.signup("Rejected Again", &pending_email, None).await;
    assert_eq!(rejected_signup.status(), 202);
    let still_no_credential = server
        .recover(&pending_email)
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(still_no_credential, json!({"accepted": true}));

    // Approve activates the tenant, emails approval, and re-verification issues the credential.
    let approved_email = address("approved");
    let confirmation = server
        .signup_and_confirm(&server.org("Approved Org"), &approved_email, None)
        .await;
    assert_eq!(confirmation["signup_status"], "pending");
    let approved_id = TenantId(confirmation["tenant_id"].as_str().unwrap().parse().unwrap());
    let before_approve = server.latest_body(&approved_email, "signup_approved").await;
    assert!(before_approve.is_none());
    let approve = server
        .admin(
            reqwest::Method::POST,
            &format!("/v1/admin/tenants/{}/approve", approved_id.0),
            None,
        )
        .await;
    assert_eq!(approve.status(), 200);
    let approved: Value = approve.json().await.unwrap();
    assert_eq!(approved["state"], "active");
    let approval_body = server
        .latest_body(&approved_email, "signup_approved")
        .await
        .unwrap();
    assert!(approval_body.contains("/sign-in"));
    let second_event = notifications.lock().await.last().cloned().unwrap();
    assert_eq!(second_event["event"], "signup.pending");
    let recover = server.recover(&approved_email).await;
    assert_eq!(recover.status(), 202);
    let token = server.verify_token(&approved_email).await;
    let confirmed: Value = server.confirm(&token).await.json().await.unwrap();
    assert_eq!(confirmed["signup_status"], "active");
    let key = confirmed["credential"]["key"].as_str().unwrap();
    let limits = server
        .client
        .get(format!("{}/v1/limits", server.base))
        .bearer_auth(key)
        .send()
        .await
        .unwrap();
    assert_eq!(limits.status(), 200);
    assert!(!approval_body.contains(key));
    hook_server.abort();
    server.cleanup().await;
}

#[tokio::test]
async fn open_mode_uses_low_limits_cap_rate_limits_and_mode_changes_do_not_affect_existing() {
    let _guard = TEST_LOCK.lock().await;
    let server = setup(SignupMode::Open, |base| {
        base["signup.open_limits"] = json!({
            "concurrent_jobs": 2,
            "processed_audio_seconds_month": 900,
            "requests_per_minute": 120
        });
        base["signup.open_spend_limit_usd"] = json!("2.5");
        base["signup.open_cap"] = json!(2);
        base["signup.rate_limit_per_hour"] = json!(100);
        base["signup.address_rate_limit_per_hour"] = json!(100);
        base["signup.deployment_rate_limit_per_hour"] = json!(100);
    })
    .await;

    let first_email = address("open-one");
    let first = server
        .signup_and_confirm(&server.org("Open One"), &first_email, None)
        .await;
    assert_eq!(first["signup_status"], "active");
    let first_key = first["credential"]["key"].as_str().unwrap();
    let first_tenant = TenantId(
        first["credential"]["tenant_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap(),
    );
    let limits: HashMap<String, i64> = sqlx::query_as::<_, (String, i64)>(
        "SELECT dimension, limit_value FROM quota_policies \
         WHERE tenant_id = $1 AND scope_kind = 'tenant'",
    )
    .bind(first_tenant.0)
    .fetch_all(server.store.pool())
    .await
    .unwrap()
    .into_iter()
    .collect();
    assert_eq!(limits.get("concurrent_jobs"), Some(&2));
    assert_eq!(limits.get("processed_audio_seconds_month"), Some(&900));
    assert_eq!(
        server
            .store
            .tenant_spend_status(first_tenant)
            .await
            .unwrap()
            .record
            .admin_limit_usd,
        Some(Decimal::new(25, 1))
    );

    let second = server
        .signup_and_confirm(&server.org("Open Two"), &address("open-two"), None)
        .await;
    assert_eq!(second["signup_status"], "active");

    // Deployment-wide cap rejects the third activation without creating a tenant.
    let third_email = address("open-three");
    let third_name = server.org("Open Three");
    let response = server.signup(&third_name, &third_email, None).await;
    assert_eq!(response.status(), 202);
    let token = server.verify_token(&third_email).await;
    let third = server.confirm(&token).await;
    assert_eq!(third.status(), 400);
    let third_names: i64 = sqlx::query_scalar("SELECT count(*) FROM tenants WHERE name = $1")
        .bind(&third_name)
        .fetch_one(server.store.pool())
        .await
        .unwrap();
    assert_eq!(third_names, 0);

    // Changing deployment mode does not affect existing tenants; closed blocks new sign-up.
    let current = server
        .admin(reqwest::Method::GET, "/v1/admin/settings", None)
        .await
        .json::<Value>()
        .await
        .unwrap();
    let version = current["version"].as_i64().unwrap();
    let saved = server
        .admin(
            reqwest::Method::POST,
            "/v1/admin/settings",
            Some(json!({
                "expected_version": version,
                "reason": "close public sign-up",
                "settings": {"signup.mode": "closed"}
            })),
        )
        .await;
    assert_eq!(saved.status(), 200);
    let saved: Value = saved.json().await.unwrap();
    assert_eq!(saved["applied"], true, "{saved}");
    let options = server
        .client
        .get(format!("{}/v1/signup", server.base))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(options["mode"], "closed");
    let closed = server
        .signup(&server.org("Closed Org"), &address("closed"), None)
        .await;
    assert_eq!(closed.status(), 403);
    let existing = server
        .client
        .get(format!("{}/v1/limits", server.base))
        .bearer_auth(first_key)
        .send()
        .await
        .unwrap();
    assert_eq!(existing.status(), 200);

    // Recovery still works for an existing tenant even while new sign-up is closed.
    let recovery = server.recover(&first_email).await;
    assert_eq!(recovery.status(), 202);
    let recovery_token = server.verify_token(&first_email).await;
    let recovered = server.confirm(&recovery_token).await;
    assert_eq!(recovered.status(), 200);
    let recovered: Value = recovered.json().await.unwrap();
    assert_eq!(recovered["signup_status"], "active");
    assert_ne!(recovered["credential"]["key"], first["credential"]["key"]);
    assert_eq!(
        recovered["credential"]["tenant_id"],
        first_tenant.0.to_string()
    );
    server.cleanup().await;
}

#[tokio::test]
async fn signup_rate_limits_are_enforced_before_existence_checks() {
    let _guard = TEST_LOCK.lock().await;
    let server = setup(SignupMode::Open, |base| {
        base["signup.rate_limit_per_hour"] = json!(2);
        base["signup.address_rate_limit_per_hour"] = json!(2);
        base["signup.deployment_rate_limit_per_hour"] = json!(100);
    })
    .await;
    for index in 0..2 {
        let response = server
            .signup(
                &server.org(&format!("Rate {index}")),
                &address(&format!("rate-{index}")),
                None,
            )
            .await;
        assert_eq!(response.status(), 202);
    }
    let limited = server
        .signup(&server.org("Rate 3"), &address("rate-3"), None)
        .await;
    assert_eq!(limited.status(), 429);
    let body: Value = limited.json().await.unwrap();
    assert_eq!(body["error"], "rate_limited");
    server.cleanup().await;

    let server = setup(SignupMode::Open, |base| {
        base["signup.rate_limit_per_hour"] = json!(100);
        base["signup.address_rate_limit_per_hour"] = json!(1);
        base["signup.deployment_rate_limit_per_hour"] = json!(100);
    })
    .await;
    let email = address("address-limit");
    assert_eq!(
        server
            .signup(&server.org("One"), &email, None)
            .await
            .status(),
        202
    );
    assert_eq!(server.recover(&email).await.status(), 429);
    server.cleanup().await;

    // Default mode is invite; closed is reachable through deployment config.
    let default = sap_server::config::SignupConfig::default();
    assert_eq!(default.mode, SignupMode::Invite);
    assert!(default.open_limits.contains_key("concurrent_jobs"));
    assert_eq!(SignupMode::parse("closed"), Some(SignupMode::Closed));
}
