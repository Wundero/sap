use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{Duration, Utc};
use rust_decimal::Decimal;
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::TenantId;
use sap_domain::cost::parse_decimal;
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, all_scopes};
use sap_server::budget_alerts::process_tenant_budget_alerts;
use sap_server::email::{
    EmailBackend, EmailBackendConfig, EmailConfig, EmailError, EmailMessagesConfig, EmailRuntime,
    OutboundEmail, SecretSource, SendReceipt, SmtpConfig, SmtpTlsMode,
};
use sap_store::{EmailContactPurpose, SpendDefaultsInput, Store, TenantSpendStatus};
use serde_json::{Value, json};
use uuid::Uuid;

const EMAIL_KEY: [u8; 32] = [9; 32];
const WEBHOOK_KEY: [u8; 32] = [7; 32];
const PANEL_URL: &str = "https://panel.example.test";

static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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

struct FailingBackend {
    permanent: bool,
}

#[async_trait]
impl EmailBackend for FailingBackend {
    async fn send(&self, _message: &OutboundEmail) -> Result<SendReceipt, EmailError> {
        if self.permanent {
            Err(EmailError::permanent(
                "synthetic permanent delivery failure",
            ))
        } else {
            Err(EmailError::temporary(
                "synthetic temporary delivery failure",
            ))
        }
    }

    fn name(&self) -> &'static str {
        "smtp"
    }
}

fn messages_config() -> EmailMessagesConfig {
    EmailMessagesConfig {
        panel_url: Some(PANEL_URL.into()),
        admin_url: Some(PANEL_URL.into()),
        address_hourly_limit: 100,
        tenant_hourly_limit: 1000,
        ..EmailMessagesConfig::default()
    }
}

fn runtime(backend: Arc<dyn EmailBackend>) -> Arc<EmailRuntime> {
    let config = EmailConfig {
        backend: EmailBackendConfig::Smtp(SmtpConfig {
            host: "localhost".into(),
            port: 1025,
            tls: SmtpTlsMode::StartTls,
            username: None,
            password: SecretSource::Env("SAP_SMTP_PASSWORD".into()),
            ca_file: None,
        }),
        from_address: "sap@example.test".into(),
        reply_to_address: None,
        rate_limit_per_second: 100,
        retention_seconds: 86_400,
        messages: messages_config(),
    };
    Arc::new(EmailRuntime::with_backend(config, backend, None))
}

fn noop_runtime() -> Arc<EmailRuntime> {
    runtime(Arc::new(NoopBackend))
}

fn db_url() -> String {
    std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_budget_alerts_test".into())
}

struct TestServer {
    store: Store,
    client: reqwest::Client,
    base: String,
    root: std::path::PathBuf,
    server: tokio::task::JoinHandle<()>,
}

async fn setup() -> TestServer {
    let store = Store::connect_with_keys(&db_url(), Some(WEBHOOK_KEY), Some(EMAIL_KEY))
        .await
        .unwrap();
    reset_defaults(&store, Some(decs(&["1", "100", "1000"])), None, false).await;
    let root = std::env::temp_dir().join(format!("sap-budget-alerts-{}", Uuid::new_v4()));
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
        email: Some(noop_runtime()),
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
    }
}

impl TestServer {
    async fn cleanup(self) {
        self.server.abort();
        let _ = tokio::fs::remove_dir_all(self.root).await;
    }

    async fn admin_key(&self) -> String {
        sap_server::admin::bootstrap_sysadmin(&self.store)
            .await
            .unwrap()
    }

    async fn create_tenant(&self, admin: &str, name: &str) -> TenantId {
        let created: Value = self
            .client
            .post(format!("{}/v1/admin/tenants", self.base))
            .bearer_auth(admin)
            .json(&json!({"name": format!("{name}-{}", Uuid::new_v4().simple())}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        TenantId(created["id"].as_str().unwrap().parse().unwrap())
    }

    async fn create_tenant_key(&self, admin: &str, tenant: TenantId, scopes: &[&str]) -> String {
        let key: Value = self
            .client
            .post(format!("{}/v1/admin/tenants/{}/keys", self.base, tenant.0))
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
        key["key"].as_str().unwrap().to_owned()
    }

    async fn create_app_key(&self, admin: &str, tenant: TenantId) -> String {
        let created: Value = self
            .client
            .post(format!("{}/v1/admin/apps", self.base))
            .bearer_auth(admin)
            .json(&json!({
                "tenant_id": tenant.0.to_string(),
                "name": format!("app-{}", Uuid::new_v4().simple())
            }))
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
        key["key"].as_str().unwrap().to_owned()
    }
}

fn dec(value: &str) -> Decimal {
    parse_decimal(value).unwrap()
}

fn decs(values: &[&str]) -> Vec<Decimal> {
    values.iter().map(|value| dec(value)).collect()
}

async fn reset_defaults(
    store: &Store,
    alerts: Option<Vec<Decimal>>,
    limit: Option<Decimal>,
    apply_to_existing: bool,
) {
    store
        .set_spend_defaults(
            &SpendDefaultsInput {
                admin_limit_usd: limit,
                tenant_limit_usd: None,
                period_unit: sap_domain::ResetUnit::Month,
                period_length: 1,
                period_start_date: chrono::NaiveDate::from_ymd_opt(2000, 1, 1).unwrap(),
                alert_amounts_usd: alerts,
                apply_to_existing,
            },
            Utc::now(),
        )
        .await
        .unwrap();
}

async fn insert_cost_record(
    store: &Store,
    tenant: TenantId,
    tenant_price: &str,
    admin_only: bool,
    billing_class: &str,
    overhead_cause: Option<&str>,
    occurred_at: chrono::DateTime<Utc>,
) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO cost_records \
         (idempotency_key, occurred_at, hour_bucket, day_bucket, tenant_id, operation, \
          dimension, category, billing_class, overhead_cause, admin_only, quantity, unit, \
          unit_price_usd, raw_cost_usd, markup_percent, markup_usd, tenant_price_usd, \
          price_source, priced, unpriced_reason) \
         VALUES ($1, $2::timestamptz, \
                 date_trunc('hour', $2::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC', \
                 date_trunc('day', $2::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC', \
                 $3, 'test', 'items', 'external_service', $4, $5, $6, 1, 'item', \
                 $7::numeric, $7::numeric, 0, 0, $7::numeric, \
                 'operator_override', true, NULL) \
         RETURNING id",
    )
    .bind(format!("budget-test:{}", Uuid::new_v4()))
    .bind(occurred_at.to_rfc3339())
    .bind(tenant.0)
    .bind(billing_class)
    .bind(overhead_cause)
    .bind(admin_only)
    .bind(tenant_price)
    .fetch_one(store.pool())
    .await
    .unwrap()
}

async fn insert_missing_price_record(
    store: &Store,
    tenant: TenantId,
    occurred_at: chrono::DateTime<Utc>,
) {
    sqlx::query(
        "INSERT INTO cost_records \
         (idempotency_key, occurred_at, hour_bucket, day_bucket, tenant_id, operation, \
          dimension, category, billing_class, admin_only, quantity, unit, unit_price_usd, \
          raw_cost_usd, markup_percent, markup_usd, tenant_price_usd, price_source, priced, \
          unpriced_reason) \
         VALUES ($1, $2::timestamptz, \
                 date_trunc('hour', $2::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC', \
                 date_trunc('day', $2::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC', \
                 $3, 'embed', 'audio_seconds', 'external_service', 'attributed', false, 1, \
                 'second', 0, 0, 0, 0, 0, 'unpriced', false, 'missing price')",
    )
    .bind(format!("budget-missing:{}", Uuid::new_v4()))
    .bind(occurred_at.to_rfc3339())
    .bind(tenant.0)
    .execute(store.pool())
    .await
    .unwrap();
}

async fn insert_adjustment_record(
    store: &Store,
    tenant: TenantId,
    corrects_id: i64,
    tenant_price: &str,
    occurred_at: chrono::DateTime<Utc>,
) {
    sqlx::query(
        "INSERT INTO cost_records \
         (idempotency_key, entry_kind, corrects_id, adjustment_reason, occurred_at, \
          hour_bucket, day_bucket, tenant_id, operation, dimension, category, billing_class, \
          admin_only, quantity, unit, unit_price_usd, raw_cost_usd, markup_percent, markup_usd, \
          tenant_price_usd, price_source, priced, unpriced_reason) \
         VALUES ($1, 'adjustment', $2, 'late correction', $3::timestamptz, \
                 date_trunc('hour', $3::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC', \
                 date_trunc('day', $3::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC', \
                 $4, 'test', 'items', 'external_service', 'attributed', false, 1, 'item', \
                 $5::numeric, $5::numeric, 0, 0, $5::numeric, 'operator_override', true, NULL)",
    )
    .bind(format!("budget-adj:{}", Uuid::new_v4()))
    .bind(corrects_id)
    .bind(occurred_at.to_rfc3339())
    .bind(tenant.0)
    .bind(tenant_price)
    .execute(store.pool())
    .await
    .unwrap();
}

async fn add_verified_contact(
    store: &Store,
    tenant: TenantId,
    purpose: EmailContactPurpose,
    label: &str,
) -> String {
    let address = format!("{label}-{}@example.test", Uuid::new_v4().simple());
    let contact = store
        .create_email_contact(tenant, purpose, &address)
        .await
        .unwrap();
    sqlx::query("UPDATE email_contacts SET verified_at = now() WHERE id = $1")
        .bind(contact.id)
        .execute(store.pool())
        .await
        .unwrap();
    address
}

async fn insert_webhook_endpoint(store: &Store, tenant: TenantId) {
    let existing: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM apps WHERE tenant_id = $1 ORDER BY created_at LIMIT 1")
            .bind(tenant.0)
            .fetch_optional(store.pool())
            .await
            .unwrap();
    let app_id = match existing {
        Some(id) => id,
        None => {
            let app_id = Uuid::now_v7();
            sqlx::query("INSERT INTO apps (id, tenant_id, name) VALUES ($1, $2, $3)")
                .bind(app_id)
                .bind(tenant.0)
                .bind(format!("budget-app-{}", Uuid::new_v4().simple()))
                .execute(store.pool())
                .await
                .unwrap();
            app_id
        }
    };
    sqlx::query(
        "INSERT INTO webhook_endpoints \
         (id, tenant_id, app_id, url, event_types, status) \
         VALUES ($1, $2, $3, 'https://example.test/hook', \
                 ARRAY['spend.limit.updated','spend.period.updated', \
                       'spend.alerts.updated','spend.alert.triggered'], 'active')",
    )
    .bind(Uuid::now_v7())
    .bind(tenant.0)
    .bind(app_id)
    .execute(store.pool())
    .await
    .unwrap();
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

async fn outbox_recipient_count(
    store: &Store,
    tenant: TenantId,
    message_type: &str,
    address: &str,
) -> i64 {
    let hash = store.email_address_hash(address).unwrap();
    sqlx::query_scalar(
        "SELECT count(*) FROM email_outbox \
         WHERE tenant_id = $1 AND message_type = $2 AND recipient_hash = $3",
    )
    .bind(tenant.0)
    .bind(message_type)
    .bind(hash)
    .fetch_one(store.pool())
    .await
    .unwrap()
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

async fn alert_history_count(store: &Store, tenant: TenantId, kind: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM tenant_budget_alert_events \
         WHERE tenant_id = $1 AND kind = $2",
    )
    .bind(tenant.0)
    .bind(kind)
    .fetch_one(store.pool())
    .await
    .unwrap()
}

#[tokio::test]
async fn defaults_isolation_and_alert_api_settings_with_audit_and_isolation() {
    let _guard = TEST_LOCK.lock().await;
    let server = setup().await;
    let admin = server.admin_key().await;

    // Out-of-box default snapshot restored by setup.
    let defaults: Value = server
        .client
        .get(format!("{}/v1/admin/spend-defaults", server.base))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(defaults["admin_limit_usd"].is_null());
    assert!(defaults["tenant_limit_usd"].is_null());
    assert_eq!(defaults["alert_amounts_usd"], json!(["1", "100", "1000"]));

    let tenant_a = server.create_tenant(&admin, "alerts-defaults-a").await;
    let tenant_b = server.create_tenant(&admin, "alerts-defaults-b").await;
    let tenant_key = server
        .create_tenant_key(&admin, tenant_a, &["usage:read", "limits:manage"])
        .await;
    let read_only_key = server
        .create_tenant_key(&admin, tenant_a, &["usage:read"])
        .await;
    let app_key = server.create_app_key(&admin, tenant_a).await;

    let status: Value = server
        .client
        .get(format!("{}/v1/budget-alerts", server.base))
        .bearer_auth(&tenant_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["tenant_id"], tenant_a.0.to_string());
    assert_eq!(status["current_spend_usd"], "0");
    assert!(status["effective_limit_usd"].is_null());
    assert_eq!(
        status["alerts"],
        json!([
            {"amount_usd": "1", "active": true},
            {"amount_usd": "100", "active": true},
            {"amount_usd": "1000", "active": true}
        ])
    );

    // Changing defaults does not alter existing tenants unless explicitly requested.
    let updated_defaults: Value = server
        .client
        .put(format!("{}/v1/admin/spend-defaults", server.base))
        .bearer_auth(&admin)
        .json(&json!({
            "admin_limit_usd": null,
            "tenant_limit_usd": null,
            "period_unit": "month",
            "period_length": 1,
            "alert_amounts_usd": ["2", "50"],
            "apply_to_existing": false
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated_defaults["alert_amounts_usd"], json!(["2", "50"]));
    let existing_a: Value = server
        .client
        .get(format!("{}/v1/budget-alerts", server.base))
        .bearer_auth(&tenant_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        existing_a["alerts"],
        json!([
            {"amount_usd": "1", "active": true},
            {"amount_usd": "100", "active": true},
            {"amount_usd": "1000", "active": true}
        ])
    );
    let tenant_c = server.create_tenant(&admin, "alerts-defaults-c").await;
    let new_tenant_alerts = server
        .store
        .tenant_budget_alerts_status(tenant_c)
        .await
        .unwrap();
    assert_eq!(
        new_tenant_alerts
            .alerts
            .iter()
            .map(|alert| alert.amount_usd.to_string())
            .collect::<Vec<_>>(),
        vec!["2", "50"]
    );

    // Explicit application updates existing tenant alerts.
    server
        .client
        .put(format!("{}/v1/admin/spend-defaults", server.base))
        .bearer_auth(&admin)
        .json(&json!({
            "admin_limit_usd": null,
            "tenant_limit_usd": null,
            "period_unit": "month",
            "period_length": 1,
            "alert_amounts_usd": ["5"],
            "apply_to_existing": true
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let applied_a: Value = server
        .client
        .get(format!("{}/v1/budget-alerts", server.base))
        .bearer_auth(&tenant_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        applied_a["alerts"],
        json!([{"amount_usd": "5", "active": true}])
    );
    let _ = tenant_b;

    // Tenant sets, admin reads/sets, history, scopes, and auth isolation.
    let set: Value = server
        .client
        .put(format!("{}/v1/budget-alerts", server.base))
        .bearer_auth(&tenant_key)
        .json(&json!({"alert_amounts_usd": ["10", "1", "10", "25"], "reason": "budget"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        set["alerts"],
        json!([
            {"amount_usd": "1", "active": true},
            {"amount_usd": "10", "active": true},
            {"amount_usd": "25", "active": true}
        ])
    );
    let denied = server
        .client
        .put(format!("{}/v1/budget-alerts", server.base))
        .bearer_auth(&read_only_key)
        .json(&json!({"alert_amounts_usd": ["2"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);
    let app_denied = server
        .client
        .get(format!("{}/v1/budget-alerts", server.base))
        .bearer_auth(&app_key)
        .send()
        .await
        .unwrap();
    assert_eq!(app_denied.status(), 403);
    let tenant_admin_denied = server
        .client
        .get(format!(
            "{}/v1/admin/tenants/{}/budget-alerts",
            server.base, tenant_a.0
        ))
        .bearer_auth(&tenant_key)
        .send()
        .await
        .unwrap();
    assert_eq!(tenant_admin_denied.status(), 403);
    let admin_read: Value = server
        .client
        .get(format!(
            "{}/v1/admin/tenants/{}/budget-alerts",
            server.base, tenant_a.0
        ))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(admin_read["tenant_id"], tenant_a.0.to_string());
    assert_eq!(admin_read["alerts"].as_array().unwrap().len(), 3);
    let admin_set: Value = server
        .client
        .put(format!(
            "{}/v1/admin/tenants/{}/budget-alerts",
            server.base, tenant_a.0
        ))
        .bearer_auth(&admin)
        .json(&json!({"alert_amounts_usd": ["3"], "reason": "plan change"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        admin_set["alerts"],
        json!([{"amount_usd": "3", "active": true}])
    );
    let tenant_b_history: Value = server
        .client
        .get(format!("{}/v1/budget-alerts/history", server.base))
        .bearer_auth(
            &server
                .create_tenant_key(&admin, tenant_b, &["usage:read"])
                .await,
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tenant_b_history["items"], json!([]));

    let actions: Vec<String> =
        sqlx::query_scalar("SELECT action FROM admin_audit WHERE tenant_id = $1 ORDER BY id")
            .bind(tenant_a.0)
            .fetch_all(server.store.pool())
            .await
            .unwrap();
    assert!(actions.iter().any(|action| action == "spend.alerts.set"));
    assert!(
        actions
            .iter()
            .any(|action| action == "spend.admin_alerts.set")
    );
    server.cleanup().await;
}

#[tokio::test]
async fn lowering_and_raising_limits_keeps_alerts_and_toggles_active_state() {
    let _guard = TEST_LOCK.lock().await;
    let server = setup().await;
    reset_defaults(
        &server.store,
        Some(decs(&["1", "100", "1000"])),
        None,
        false,
    )
    .await;
    let admin = server.admin_key().await;
    let tenant = server.create_tenant(&admin, "alerts-limits").await;
    let tenant_key = server
        .create_tenant_key(&admin, tenant, &["usage:read", "limits:manage"])
        .await;

    server
        .client
        .put(format!(
            "{}/v1/admin/tenants/{}/spend-limit",
            server.base, tenant.0
        ))
        .bearer_auth(&admin)
        .json(&json!({"limit_usd": "50"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let lowered: Value = server
        .client
        .get(format!("{}/v1/budget-alerts", server.base))
        .bearer_auth(&tenant_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(lowered["effective_limit_usd"], "50");
    assert_eq!(
        lowered["alerts"],
        json!([
            {"amount_usd": "1", "active": true},
            {"amount_usd": "100", "active": false},
            {"amount_usd": "1000", "active": false}
        ])
    );

    // A new amount above the limit is rejected, while existing inactive ones may remain.
    let rejected = server
        .client
        .put(format!("{}/v1/budget-alerts", server.base))
        .bearer_auth(&tenant_key)
        .json(&json!({"alert_amounts_usd": ["1", "60", "100"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), 400);
    let kept: Value = server
        .client
        .put(format!("{}/v1/budget-alerts", server.base))
        .bearer_auth(&tenant_key)
        .json(&json!({"alert_amounts_usd": ["1", "100"]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        kept["alerts"],
        json!([
            {"amount_usd": "1", "active": true},
            {"amount_usd": "100", "active": false}
        ])
    );

    // Raising the limit reactivates the retained alert.
    server
        .client
        .put(format!(
            "{}/v1/admin/tenants/{}/spend-limit",
            server.base, tenant.0
        ))
        .bearer_auth(&admin)
        .json(&json!({"limit_usd": "150"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let raised: Value = server
        .client
        .get(format!("{}/v1/budget-alerts", server.base))
        .bearer_auth(&tenant_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        raised["alerts"],
        json!([
            {"amount_usd": "1", "active": true},
            {"amount_usd": "100", "active": true}
        ])
    );

    // Tenant self-limit below admin max also deactivates above it.
    server
        .client
        .put(format!("{}/v1/spend-limit", server.base))
        .bearer_auth(&tenant_key)
        .json(&json!({"limit_usd": "20"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let self_limited: Value = server
        .client
        .get(format!("{}/v1/budget-alerts", server.base))
        .bearer_auth(&tenant_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        self_limited["alerts"],
        json!([
            {"amount_usd": "1", "active": true},
            {"amount_usd": "100", "active": false}
        ])
    );
    let rejected_self = server
        .client
        .put(format!("{}/v1/budget-alerts", server.base))
        .bearer_auth(&tenant_key)
        .json(&json!({"alert_amounts_usd": ["30"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(rejected_self.status(), 400);
    // Removing both limits makes all alerts active again.
    server
        .client
        .put(format!(
            "{}/v1/admin/tenants/{}/spend-limit",
            server.base, tenant.0
        ))
        .bearer_auth(&admin)
        .json(&json!({"limit_usd": null}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    server
        .client
        .delete(format!("{}/v1/spend-limit", server.base))
        .bearer_auth(&tenant_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let unlimited: Value = server
        .client
        .get(format!("{}/v1/budget-alerts", server.base))
        .bearer_auth(&tenant_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        unlimited["alerts"],
        json!([
            {"amount_usd": "1", "active": true},
            {"amount_usd": "100", "active": true}
        ])
    );
    server.cleanup().await;
}

#[tokio::test]
async fn coalesces_thresholds_sends_distinct_limit_alert_and_publishes_webhook() {
    let _guard = TEST_LOCK.lock().await;
    let server = setup().await;
    reset_defaults(
        &server.store,
        Some(decs(&["1", "100", "1000"])),
        None,
        false,
    )
    .await;
    let admin = server.admin_key().await;
    let tenant = server.create_tenant(&admin, "alerts-coalesce").await;
    let tenant_key = server
        .create_tenant_key(&admin, tenant, &["usage:read", "limits:manage"])
        .await;
    let noop = noop_runtime();
    let contact = add_verified_contact(
        &server.store,
        tenant,
        EmailContactPurpose::Billing,
        "billing",
    )
    .await;
    insert_webhook_endpoint(&server.store, tenant).await;
    let now = Utc::now();
    let original = insert_cost_record(
        &server.store,
        tenant,
        "1500",
        false,
        "attributed",
        None,
        now,
    )
    .await;

    // A large crossing fires all three thresholds in one coalesced message.
    let transition = process_tenant_budget_alerts(&server.store, Some(&noop), tenant, now)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(transition.fired_thresholds_usd, decs(&["1", "100", "1000"]));
    assert!(!transition.limit_reached);
    assert_eq!(
        alert_history_count(&server.store, tenant, "threshold").await,
        3
    );
    assert_eq!(outbox_count(&server.store, tenant, "budget_alert").await, 1);
    let body = latest_outbox_body(&server.store, tenant, "budget_alert")
        .await
        .unwrap();
    assert!(body.contains("$1"));
    assert!(body.contains("$100"));
    assert!(body.contains("$1000"));
    assert_eq!(
        outbox_recipient_count(&server.store, tenant, "budget_alert", &contact).await,
        1
    );
    let event_data: Value = sqlx::query_scalar(
        "SELECT data FROM webhook_events \
         WHERE tenant_id = $1 AND event_type = 'spend.alert.triggered' \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(tenant.0)
    .fetch_one(server.store.pool())
    .await
    .unwrap();
    assert_eq!(event_data["thresholds_usd"], json!(["1", "100", "1000"]));
    assert_eq!(event_data["limit_reached"], false);
    assert_eq!(event_data["current_spend_usd"], "1500");
    let deliveries: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM webhook_deliveries d \
         JOIN webhook_events e ON e.id = d.event_id \
         WHERE e.tenant_id = $1 AND e.event_type = 'spend.alert.triggered'",
    )
    .bind(tenant.0)
    .fetch_one(server.store.pool())
    .await
    .unwrap();
    assert_eq!(deliveries, 1);

    // Re-evaluation and a retry do not duplicate anything.
    assert!(
        process_tenant_budget_alerts(&server.store, Some(&noop), tenant, now)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(outbox_count(&server.store, tenant, "budget_alert").await, 1);
    assert_eq!(
        alert_history_count(&server.store, tenant, "threshold").await,
        3
    );

    // Reaching the limit sends its own distinct alert and history entry.
    server
        .client
        .put(format!(
            "{}/v1/admin/tenants/{}/spend-limit",
            server.base, tenant.0
        ))
        .bearer_auth(&admin)
        .json(&json!({"limit_usd": "100"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let limit_transition = process_tenant_budget_alerts(&server.store, Some(&noop), tenant, now)
        .await
        .unwrap()
        .unwrap();
    assert!(limit_transition.limit_reached);
    assert!(limit_transition.fired_thresholds_usd.is_empty());
    assert_eq!(
        alert_history_count(&server.store, tenant, "limit_reached").await,
        1
    );
    assert_eq!(
        outbox_count(&server.store, tenant, "spend_limit_reached").await,
        1
    );
    assert_eq!(outbox_count(&server.store, tenant, "budget_alert").await, 1);
    let limit_body = latest_outbox_body(&server.store, tenant, "spend_limit_reached")
        .await
        .unwrap();
    assert!(!limit_body.contains("/unsubscribe"));
    let limit_event: Value = sqlx::query_scalar(
        "SELECT data FROM webhook_events \
         WHERE tenant_id = $1 AND event_type = 'spend.alert.triggered' \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(tenant.0)
    .fetch_one(server.store.pool())
    .await
    .unwrap();
    assert_eq!(limit_event["limit_reached"], true);
    assert_eq!(limit_event["thresholds_usd"], json!([]));

    // Adjustments use the same period and are reflected in history/status.
    insert_adjustment_record(&server.store, tenant, original, "100", now).await;
    let adjusted = server
        .store
        .budget_alert_history(tenant, 100)
        .await
        .unwrap();
    assert!(adjusted.len() >= 4);
    let current: Value = server
        .client
        .get(format!("{}/v1/budget-alerts", server.base))
        .bearer_auth(&tenant_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(current["current_spend_usd"], "1600");
    server.cleanup().await;
}

#[tokio::test]
async fn multi_replica_retry_idempotency_and_delivery_failure_handling() {
    let _guard = TEST_LOCK.lock().await;
    let server = setup().await;
    reset_defaults(&server.store, Some(decs(&["1", "100"])), None, false).await;
    let admin = server.admin_key().await;
    let tenant = server.create_tenant(&admin, "alerts-replicas").await;
    add_verified_contact(
        &server.store,
        tenant,
        EmailContactPurpose::Billing,
        "billing",
    )
    .await;
    let now = Utc::now();
    insert_cost_record(&server.store, tenant, "150", false, "attributed", None, now).await;
    let noop = noop_runtime();

    // Concurrent replicas serialize on the spend row and unique history.
    let store_a = server.store.clone();
    let store_b = server.store.clone();
    let runtime_a = noop.clone();
    let runtime_b = noop.clone();
    let first = tokio::spawn(async move {
        process_tenant_budget_alerts(&store_a, Some(&runtime_a), tenant, now)
            .await
            .unwrap()
    });
    let second = tokio::spawn(async move {
        process_tenant_budget_alerts(&store_b, Some(&runtime_b), tenant, now)
            .await
            .unwrap()
    });
    let results = [first.await.unwrap(), second.await.unwrap()];
    assert_eq!(
        results.iter().filter(|result| result.is_some()).count(),
        1,
        "exactly one replica fires the batch"
    );
    assert_eq!(
        alert_history_count(&server.store, tenant, "threshold").await,
        2
    );
    assert_eq!(outbox_count(&server.store, tenant, "budget_alert").await, 1);
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM webhook_events \
         WHERE tenant_id = $1 AND event_type = 'spend.alert.triggered'",
    )
    .bind(tenant.0)
    .fetch_one(server.store.pool())
    .await
    .unwrap();
    assert_eq!(events, 1);

    // A second tenant exercises temporary failure, retry, and permanent failure.
    let failing_tenant = server.create_tenant(&admin, "alerts-delivery").await;
    add_verified_contact(
        &server.store,
        failing_tenant,
        EmailContactPurpose::Billing,
        "delivery",
    )
    .await;
    insert_cost_record(
        &server.store,
        failing_tenant,
        "5",
        false,
        "attributed",
        None,
        now,
    )
    .await;
    let temporary = runtime(Arc::new(FailingBackend { permanent: false }));
    let transition =
        process_tenant_budget_alerts(&server.store, Some(&temporary), failing_tenant, now)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(transition.fired_thresholds_usd, decs(&["1"]));
    let outbox_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM email_outbox \
         WHERE tenant_id = $1 AND message_type = 'budget_alert' LIMIT 1",
    )
    .bind(failing_tenant.0)
    .fetch_one(server.store.pool())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE email_outbox SET status = 'failed' \
         WHERE status = 'pending' AND id <> $1",
    )
    .bind(outbox_id)
    .execute(server.store.pool())
    .await
    .unwrap();
    assert!(
        sap_server::email::process_once(&server.store, &temporary)
            .await
            .unwrap()
    );
    let (status, attempts, last_error): (String, i32, Option<String>) =
        sqlx::query_as("SELECT status, attempts, last_error FROM email_outbox WHERE id = $1")
            .bind(outbox_id)
            .fetch_one(server.store.pool())
            .await
            .unwrap();
    assert_eq!(status, "pending");
    assert_eq!(attempts, 1);
    assert!(last_error.unwrap().contains("temporary"));

    // Re-evaluation does not enqueue duplicates after a delivery failure.
    assert!(
        process_tenant_budget_alerts(&server.store, Some(&temporary), failing_tenant, now)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        outbox_count(&server.store, failing_tenant, "budget_alert").await,
        1
    );

    // Make the retry immediately due; a healthy backend completes the delivery.
    sqlx::query("UPDATE email_outbox SET next_attempt_at = now() WHERE id = $1")
        .bind(outbox_id)
        .execute(server.store.pool())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE email_outbox SET status = 'failed' \
         WHERE status = 'pending' AND id <> $1",
    )
    .bind(outbox_id)
    .execute(server.store.pool())
    .await
    .unwrap();
    assert!(
        sap_server::email::process_once(&server.store, &noop)
            .await
            .unwrap()
    );
    let (status, attempts, provider): (String, i32, Option<String>) = sqlx::query_as(
        "SELECT status, attempts, provider_message_id FROM email_outbox WHERE id = $1",
    )
    .bind(outbox_id)
    .fetch_one(server.store.pool())
    .await
    .unwrap();
    assert_eq!(status, "sent");
    assert_eq!(attempts, 2);
    assert_eq!(provider.as_deref(), Some("noop"));

    // Permanent failure marks the outbox row failed without re-firing alerts.
    let permanent_tenant = server.create_tenant(&admin, "alerts-permanent").await;
    add_verified_contact(
        &server.store,
        permanent_tenant,
        EmailContactPurpose::Billing,
        "permanent",
    )
    .await;
    insert_cost_record(
        &server.store,
        permanent_tenant,
        "5",
        false,
        "attributed",
        None,
        now,
    )
    .await;
    let permanent = runtime(Arc::new(FailingBackend { permanent: true }));
    process_tenant_budget_alerts(&server.store, Some(&permanent), permanent_tenant, now)
        .await
        .unwrap()
        .unwrap();
    let permanent_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM email_outbox \
         WHERE tenant_id = $1 AND message_type = 'budget_alert' LIMIT 1",
    )
    .bind(permanent_tenant.0)
    .fetch_one(server.store.pool())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE email_outbox SET status = 'failed' \
         WHERE status = 'pending' AND id <> $1",
    )
    .bind(permanent_id)
    .execute(server.store.pool())
    .await
    .unwrap();
    assert!(
        sap_server::email::process_once(&server.store, &permanent)
            .await
            .unwrap()
    );
    let status: String = sqlx::query_scalar("SELECT status FROM email_outbox WHERE id = $1")
        .bind(permanent_id)
        .fetch_one(server.store.pool())
        .await
        .unwrap();
    assert_eq!(status, "failed");
    assert!(
        process_tenant_budget_alerts(&server.store, Some(&permanent), permanent_tenant, now)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        outbox_count(&server.store, permanent_tenant, "budget_alert").await,
        1
    );
    server.cleanup().await;
}

#[tokio::test]
async fn period_reset_rearms_alerts_and_late_corrections_trigger_once() {
    let _guard = TEST_LOCK.lock().await;
    let server = setup().await;
    reset_defaults(
        &server.store,
        Some(decs(&["1", "100", "1000"])),
        None,
        false,
    )
    .await;
    let admin = server.admin_key().await;
    let tenant = server.create_tenant(&admin, "alerts-reset").await;
    add_verified_contact(
        &server.store,
        tenant,
        EmailContactPurpose::Billing,
        "billing",
    )
    .await;
    // Use a deterministic one-day period starting now so the next reset is clear.
    server
        .store
        .set_spend_reset_period(tenant, sap_domain::ResetUnit::Day, 1, None, true)
        .await
        .unwrap();
    let status: TenantSpendStatus = server.store.tenant_spend_status(tenant).await.unwrap();
    let period_start = status.record.period_start;
    let next_reset = status.record.next_reset_at;
    let now = period_start + Duration::hours(1);
    let noop = noop_runtime();

    let original =
        insert_cost_record(&server.store, tenant, "5", false, "attributed", None, now).await;
    let transition = process_tenant_budget_alerts(&server.store, Some(&noop), tenant, now)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(transition.fired_thresholds_usd, decs(&["1"]));
    assert_eq!(
        alert_history_count(&server.store, tenant, "threshold").await,
        1
    );

    // A late correction crossing $100 fires only the new threshold.
    insert_adjustment_record(&server.store, tenant, original, "100", now).await;
    let correction = process_tenant_budget_alerts(&server.store, Some(&noop), tenant, now)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(correction.fired_thresholds_usd, decs(&["100"]));
    assert_eq!(
        alert_history_count(&server.store, tenant, "threshold").await,
        2
    );
    // A negative correction does not re-fire existing alerts.
    insert_adjustment_record(&server.store, tenant, original, "-50", now).await;
    assert!(
        process_tenant_budget_alerts(&server.store, Some(&noop), tenant, now)
            .await
            .unwrap()
            .is_none()
    );
    // A later correction crossing $1000 fires only the new threshold.
    insert_adjustment_record(&server.store, tenant, original, "1000", now).await;
    let correction = process_tenant_budget_alerts(&server.store, Some(&noop), tenant, now)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(correction.fired_thresholds_usd, decs(&["1000"]));
    assert_eq!(
        alert_history_count(&server.store, tenant, "threshold").await,
        3
    );

    // Work in the next period re-arms alerts even though the same amounts fired before.
    let future_now = next_reset + Duration::hours(1);
    insert_cost_record(
        &server.store,
        tenant,
        "2",
        false,
        "attributed",
        None,
        next_reset + Duration::minutes(30),
    )
    .await;
    let next_period = process_tenant_budget_alerts(&server.store, Some(&noop), tenant, future_now)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next_period.period_start, next_reset);
    assert_eq!(next_period.fired_thresholds_usd, decs(&["1"]));
    assert_eq!(
        alert_history_count(&server.store, tenant, "threshold").await,
        4
    );
    assert_eq!(outbox_count(&server.store, tenant, "budget_alert").await, 4);
    assert!(
        process_tenant_budget_alerts(&server.store, Some(&noop), tenant, future_now)
            .await
            .unwrap()
            .is_none()
    );
    server.cleanup().await;
}

#[tokio::test]
async fn overhead_email_and_missing_prices_never_count_or_trigger() {
    let _guard = TEST_LOCK.lock().await;
    let server = setup().await;
    reset_defaults(&server.store, Some(decs(&["1"])), Some(dec("1")), false).await;
    let admin = server.admin_key().await;
    let tenant = server.create_tenant(&admin, "alerts-overhead").await;
    add_verified_contact(
        &server.store,
        tenant,
        EmailContactPurpose::Billing,
        "billing",
    )
    .await;
    let now = Utc::now();
    insert_cost_record(
        &server.store,
        tenant,
        "0",
        true,
        "overhead",
        Some("email"),
        now,
    )
    .await;
    insert_cost_record(
        &server.store,
        tenant,
        "0",
        true,
        "overhead",
        Some("failed_attempt"),
        now,
    )
    .await;
    insert_cost_record(&server.store, tenant, "0", true, "idle", None, now).await;
    insert_missing_price_record(&server.store, tenant, now).await;
    let noop = noop_runtime();
    assert!(
        process_tenant_budget_alerts(&server.store, Some(&noop), tenant, now)
            .await
            .unwrap()
            .is_none(),
        "overhead and unpriced rows must not trigger alerts or limits"
    );
    assert_eq!(
        alert_history_count(&server.store, tenant, "threshold").await,
        0
    );
    assert_eq!(
        alert_history_count(&server.store, tenant, "limit_reached").await,
        0
    );
    assert_eq!(outbox_count(&server.store, tenant, "budget_alert").await, 0);
    assert_eq!(
        outbox_count(&server.store, tenant, "spend_limit_reached").await,
        0
    );
    let status = server.store.tenant_spend_status(tenant).await.unwrap();
    assert_eq!(status.current_spend_usd, Decimal::ZERO);

    // Real attributed tenant price does trigger both threshold and limit.
    insert_cost_record(&server.store, tenant, "1.5", false, "attributed", None, now).await;
    let transition = process_tenant_budget_alerts(&server.store, Some(&noop), tenant, now)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(transition.fired_thresholds_usd, decs(&["1"]));
    assert!(transition.limit_reached);
    assert_eq!(
        alert_history_count(&server.store, tenant, "threshold").await,
        1
    );
    assert_eq!(
        alert_history_count(&server.store, tenant, "limit_reached").await,
        1
    );
    server.cleanup().await;
}

#[tokio::test]
async fn optional_preferences_verified_billing_recipients_isolation_and_privacy() {
    let _guard = TEST_LOCK.lock().await;
    let server = setup().await;
    reset_defaults(&server.store, Some(decs(&["1"])), Some(dec("100")), false).await;
    let admin = server.admin_key().await;
    let tenant_a = server.create_tenant(&admin, "alerts-privacy-a").await;
    let tenant_b = server.create_tenant(&admin, "alerts-privacy-b").await;
    let tenant_a_key = server
        .create_tenant_key(&admin, tenant_a, &["usage:read", "limits:manage"])
        .await;
    let tenant_b_key = server
        .create_tenant_key(&admin, tenant_b, &["usage:read"])
        .await;

    let opted_in = add_verified_contact(
        &server.store,
        tenant_a,
        EmailContactPurpose::Billing,
        "optin",
    )
    .await;
    let opted_out = add_verified_contact(
        &server.store,
        tenant_a,
        EmailContactPurpose::Billing,
        "optout",
    )
    .await;
    let security = add_verified_contact(
        &server.store,
        tenant_a,
        EmailContactPurpose::Security,
        "security",
    )
    .await;
    let unverified = format!("unverified-{}@example.test", Uuid::new_v4().simple());
    let unverified_contact = server
        .store
        .create_email_contact(tenant_a, EmailContactPurpose::Billing, &unverified)
        .await
        .unwrap();
    let opted_out_contact = server
        .store
        .list_email_contacts(tenant_a)
        .await
        .unwrap()
        .into_iter()
        .find(|contact| contact.address == opted_out)
        .unwrap();
    server
        .store
        .set_contact_email_preference(
            tenant_a,
            opted_out_contact.id,
            sap_store::EmailMessageKind::BudgetAlert,
            false,
        )
        .await
        .unwrap();
    let _ = unverified_contact;

    insert_webhook_endpoint(&server.store, tenant_a).await;
    insert_webhook_endpoint(&server.store, tenant_b).await;
    let now = Utc::now();
    insert_cost_record(
        &server.store,
        tenant_a,
        "150",
        false,
        "attributed",
        None,
        now,
    )
    .await;
    // Tenant B has spend too but must not receive tenant A's alerts or events.
    insert_cost_record(
        &server.store,
        tenant_b,
        "0.5",
        false,
        "attributed",
        None,
        now,
    )
    .await;
    let noop = noop_runtime();
    let transition = process_tenant_budget_alerts(&server.store, Some(&noop), tenant_a, now)
        .await
        .unwrap()
        .unwrap();
    assert!(transition.limit_reached);
    assert_eq!(transition.fired_thresholds_usd, decs(&["1"]));

    assert_eq!(
        outbox_recipient_count(&server.store, tenant_a, "budget_alert", &opted_in).await,
        1
    );
    assert_eq!(
        outbox_recipient_count(&server.store, tenant_a, "budget_alert", &opted_out).await,
        0
    );
    assert_eq!(
        outbox_recipient_count(&server.store, tenant_a, "budget_alert", &security).await,
        0
    );
    assert_eq!(
        outbox_recipient_count(&server.store, tenant_a, "budget_alert", &unverified).await,
        0
    );
    // Limit-reached is mandatory for every verified billing contact.
    assert_eq!(
        outbox_recipient_count(&server.store, tenant_a, "spend_limit_reached", &opted_in).await,
        1
    );
    assert_eq!(
        outbox_recipient_count(&server.store, tenant_a, "spend_limit_reached", &opted_out).await,
        1
    );
    assert_eq!(
        outbox_recipient_count(&server.store, tenant_a, "spend_limit_reached", &security).await,
        0
    );

    // Tenant history/settings are isolated; other tenant has no alerts.
    let history_a: Value = server
        .client
        .get(format!("{}/v1/budget-alerts/history", server.base))
        .bearer_auth(&tenant_a_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(history_a["items"].as_array().unwrap().len(), 2);
    let history_b: Value = server
        .client
        .get(format!("{}/v1/budget-alerts/history", server.base))
        .bearer_auth(&tenant_b_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(history_b["items"], json!([]));
    let tenant_b_events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM webhook_events \
         WHERE tenant_id = $1 AND event_type = 'spend.alert.triggered'",
    )
    .bind(tenant_b.0)
    .fetch_one(server.store.pool())
    .await
    .unwrap();
    assert_eq!(tenant_b_events, 0);

    // Admin and public responses expose internal IDs and amounts, never addresses/content.
    for response in [
        server
            .client
            .get(format!(
                "{}/v1/admin/tenants/{}/budget-alerts",
                server.base, tenant_a.0
            ))
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap(),
        server
            .client
            .get(format!(
                "{}/v1/admin/tenants/{}/budget-alerts/history",
                server.base, tenant_a.0
            ))
            .bearer_auth(&admin)
            .send()
            .await
            .unwrap(),
        server
            .client
            .get(format!("{}/v1/budget-alerts/history", server.base))
            .bearer_auth(&tenant_a_key)
            .send()
            .await
            .unwrap(),
    ] {
        let text = response.text().await.unwrap();
        for address in [&opted_in, &opted_out, &security, &unverified] {
            assert!(!text.contains(address));
        }
        assert!(!text.to_ascii_lowercase().contains("example.test"));
        assert!(!text.contains("budget alert"));
        let value: Value = serde_json::from_str(&text).unwrap();
        if let Some(items) = value["items"].as_array() {
            for item in items {
                assert!(item["tenant_id"].is_string());
                assert!(item.get("recipient").is_none());
                assert!(item.get("body").is_none());
            }
        }
    }
    server.cleanup().await;
}
