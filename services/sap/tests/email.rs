use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use rust_decimal::Decimal;
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::TenantId;
use sap_domain::cost::{PriceBook, PricingEngine, parse_decimal};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService};
use sap_server::email::{
    EmailBackend, EmailBackendConfig, EmailConfig, EmailError, EmailRuntime, OutboundEmail,
    SecretSource, SendReceipt, SesConfig, SmtpConfig, SmtpTlsMode, SnsHttp, SnsVerifier,
};
use sap_store::{
    EmailFailureKind, EmailPriority, EmailStatsFilter, NewEmailMessage, Store, StoreError,
};
use serde_json::{Value, json};
use uuid::Uuid;

const EMAIL_KEY: [u8; 32] = [9; 32];
const WEBHOOK_KEY: [u8; 32] = [7; 32];
const CERT_PEM: &str = include_str!("fixtures/email-cert.pem");
const KEY_PEM: &str = include_str!("fixtures/email-key.pem");

static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn db_url() -> String {
    std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_email_test".into())
}

async fn store() -> Store {
    Store::connect_with_keys(&db_url(), Some(WEBHOOK_KEY), Some(EMAIL_KEY))
        .await
        .unwrap()
}

async fn clean_store() -> Store {
    let store = store().await;
    sqlx::query("DELETE FROM email_outbox")
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM email_suppressions")
        .execute(store.pool())
        .await
        .unwrap();
    store
}

fn suffix() -> String {
    Uuid::new_v4().simple().to_string()
}

fn message(
    key: &str,
    tenant: Option<TenantId>,
    message_type: &str,
    priority: EmailPriority,
    to: &str,
) -> NewEmailMessage {
    NewEmailMessage {
        idempotency_key: format!("{key}:{}", suffix()),
        tenant_id: tenant,
        message_type: message_type.into(),
        priority,
        recipient: to.into(),
        subject: "Subject line".into(),
        text_body: "Plain body".into(),
        html_body: Some("<p>HTML body</p>".into()),
        attachment_bytes: 0,
    }
}

#[tokio::test]
async fn outbox_encrypts_addresses_never_debugs_them_and_prunes_terminal_rows() {
    let _guard = TEST_LOCK.lock().await;
    let store = clean_store().await;
    let tenant = TenantId::new();
    let address = format!("Person-{}@Example.COM", suffix());
    let id = store
        .enqueue_email(&message(
            "encrypt",
            Some(tenant),
            "verify_email",
            EmailPriority::Verification,
            &address,
        ))
        .await
        .unwrap();
    let row = sqlx::query(
        "SELECT recipient_ciphertext, recipient_hash, status FROM email_outbox WHERE id = $1",
    )
    .bind(id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    let ciphertext: String = sqlx::Row::try_get(&row, "recipient_ciphertext").unwrap();
    let hash: String = sqlx::Row::try_get(&row, "recipient_hash").unwrap();
    assert!(ciphertext.starts_with("v1:"));
    assert!(!ciphertext.to_ascii_lowercase().contains("example.com"));
    assert!(!ciphertext.to_ascii_lowercase().contains("person-"));
    assert_eq!(hash.len(), 64);
    assert!(!hash.contains("example"));

    let claimed = store.claim_email_outbox(10).await.unwrap().unwrap();
    assert_eq!(claimed.id, id);
    assert_eq!(claimed.recipient, address.to_ascii_lowercase());
    let debug = format!("{claimed:?}");
    assert!(!debug.to_ascii_lowercase().contains("example.com"));
    assert!(!debug.contains("Subject line"));
    assert!(debug.contains("[redacted]"));

    store
        .complete_email_send(id, claimed.attempts, "smtp", "<smtp-message@example.test>")
        .await
        .unwrap();
    sqlx::query("UPDATE email_outbox SET created_at = now() - interval '40 days' WHERE id = $1")
        .bind(id)
        .execute(store.pool())
        .await
        .unwrap();
    let pending_id = store
        .enqueue_email(&message(
            "pending-old",
            Some(tenant),
            "verify_email",
            EmailPriority::Verification,
            &format!("pending-{}@example.com", suffix()),
        ))
        .await
        .unwrap();
    sqlx::query("UPDATE email_outbox SET created_at = now() - interval '40 days' WHERE id = $1")
        .bind(pending_id)
        .execute(store.pool())
        .await
        .unwrap();
    let deleted = store
        .prune_email_outbox(Duration::from_secs(30 * 24 * 60 * 60))
        .await
        .unwrap();
    assert_eq!(deleted, 2);
    let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM email_outbox WHERE id = $1")
        .bind(id)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(remaining, 0);
    let pending_remaining: i64 =
        sqlx::query_scalar("SELECT count(*) FROM email_outbox WHERE id = $1")
            .bind(pending_id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(pending_remaining, 0);
}

#[tokio::test]
async fn outbox_retries_increasing_delays_stops_permanent_and_prioritises_verification() {
    let _guard = TEST_LOCK.lock().await;
    let store = clean_store().await;
    let tenant = TenantId::new();
    let alert_id = store
        .enqueue_email(&message(
            "priority-alert",
            Some(tenant),
            "budget_alert",
            EmailPriority::Alert,
            &format!("alert-{}@example.com", suffix()),
        ))
        .await
        .unwrap();
    let verify_id = store
        .enqueue_email(&message(
            "priority-verify",
            Some(tenant),
            "verify_email",
            EmailPriority::Verification,
            &format!("verify-{}@example.com", suffix()),
        ))
        .await
        .unwrap();
    let first = store.claim_email_outbox(1).await.unwrap().unwrap();
    assert_eq!(first.id, verify_id);
    // Rate limit of one per second blocks an immediate second claim.
    assert!(store.claim_email_outbox(1).await.unwrap().is_none());
    sqlx::query("UPDATE email_outbox SET last_attempt_at = now() - interval '2 seconds'")
        .execute(store.pool())
        .await
        .unwrap();
    let second = store.claim_email_outbox(10).await.unwrap().unwrap();
    assert_eq!(second.id, alert_id);

    // First temporary failure schedules roughly 30 seconds.
    store
        .fail_email_send(
            alert_id,
            second.attempts,
            EmailFailureKind::Temporary,
            "temporary 451",
            None,
        )
        .await
        .unwrap();
    let delay1: f64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM (next_attempt_at - now()))::double precision \
         FROM email_outbox WHERE id = $1",
    )
    .bind(alert_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!((20.0..=45.0).contains(&delay1), "delay1={delay1}");
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT status FROM email_outbox WHERE id = $1")
            .bind(alert_id)
            .fetch_one(store.pool())
            .await
            .unwrap(),
        "pending"
    );

    // Crash before completion leaves it pending and claimable again after the lease.
    sqlx::query(
        "UPDATE email_outbox SET next_attempt_at = now() - interval '1 second' WHERE id = $1",
    )
    .bind(alert_id)
    .execute(store.pool())
    .await
    .unwrap();
    let retry = store.claim_email_outbox(10).await.unwrap().unwrap();
    assert_eq!(retry.id, alert_id);
    assert_eq!(retry.attempts, second.attempts + 1);
    store
        .fail_email_send(
            alert_id,
            retry.attempts,
            EmailFailureKind::Temporary,
            "temporary again",
            None,
        )
        .await
        .unwrap();
    let delay2: f64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM (next_attempt_at - now()))::double precision \
         FROM email_outbox WHERE id = $1",
    )
    .bind(alert_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(delay2 > delay1, "delay2={delay2} delay1={delay1}");

    // Permanent failure stops retries immediately.
    sqlx::query(
        "UPDATE email_outbox SET next_attempt_at = now() - interval '1 second' WHERE id = $1",
    )
    .bind(alert_id)
    .execute(store.pool())
    .await
    .unwrap();
    let permanent = store.claim_email_outbox(10).await.unwrap().unwrap();
    store
        .fail_email_send(
            alert_id,
            permanent.attempts,
            EmailFailureKind::Permanent,
            "permanent 550 to person@example.com",
            None,
        )
        .await
        .unwrap();
    let (status, last_error): (String, Option<String>) =
        sqlx::query_as("SELECT status, last_error FROM email_outbox WHERE id = $1")
            .bind(alert_id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(status, "failed");
    let last_error = last_error.unwrap();
    assert!(last_error.contains("[redacted]"));
    assert!(!last_error.to_ascii_lowercase().contains("example.com"));

    // A permanent rejection is terminal and never re-claimed.
    sqlx::query(
        "UPDATE email_outbox SET next_attempt_at = now() - interval '1 second' WHERE id = $1",
    )
    .bind(alert_id)
    .execute(store.pool())
    .await
    .unwrap();
    let next = store.claim_email_outbox(10).await.unwrap();
    assert!(
        next.is_none() || next.as_ref().is_some_and(|item| item.id != alert_id),
        "permanent failure must not be claimed again"
    );
    let _ = first;
}

#[tokio::test]
async fn accepted_retries_record_admin_only_cost_and_stats_by_type_and_tenant() {
    let _guard = TEST_LOCK.lock().await;
    let store = clean_store().await;
    let tenant = TenantId::new();
    let address = format!("cost-{}@example.com", suffix());
    let id = store
        .enqueue_email(&message(
            "cost-message",
            Some(tenant),
            "verify_email",
            EmailPriority::Verification,
            &address,
        ))
        .await
        .unwrap();
    // Simulate one accepted send, then a crash/retry that is accepted again.
    let first = store.claim_email_outbox(10).await.unwrap().unwrap();
    store
        .complete_email_send(id, first.attempts, "ses", "ses-accepted-1")
        .await
        .unwrap();
    sqlx::query(
        "UPDATE email_outbox SET status = 'pending', next_attempt_at = now() - interval '1 second', \
            last_attempt_at = now() - interval '2 seconds' WHERE id = $1",
    )
    .bind(id)
    .execute(store.pool())
    .await
    .unwrap();
    let second = store.claim_email_outbox(10).await.unwrap().unwrap();
    store
        .complete_email_send(id, second.attempts, "ses", "ses-accepted-2")
        .await
        .unwrap();

    // Add a permanently failed alert and a blocked message for stats.
    let alert_id = store
        .enqueue_email(&message(
            "cost-alert",
            Some(tenant),
            "budget_alert",
            EmailPriority::Alert,
            &format!("alert-{}@example.com", suffix()),
        ))
        .await
        .unwrap();
    sqlx::query("UPDATE email_outbox SET last_attempt_at = now() - interval '2 seconds'")
        .execute(store.pool())
        .await
        .unwrap();
    let alert = store.claim_email_outbox(10).await.unwrap().unwrap();
    assert_eq!(alert.id, alert_id);
    store
        .fail_email_send(
            alert_id,
            alert.attempts,
            EmailFailureKind::Permanent,
            "rejected",
            None,
        )
        .await
        .unwrap();

    let usage = sqlx::query(
        "SELECT id, idempotency_key, tenant_id, app_id, operation, dimension, amount, \
                billable, overhead_cause, resource_id, stage \
         FROM usage_records WHERE operation = 'email' AND dimension = 'items' \
           AND idempotency_key LIKE $1 ORDER BY id",
    )
    .bind(format!("email:{id}:attempt:%"))
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(
        usage.len(),
        2,
        "both provider-reaching accepts are recorded"
    );
    for row in &usage {
        assert_eq!(
            sqlx::Row::try_get::<Uuid, _>(row, "tenant_id").unwrap(),
            Uuid::nil()
        );
        assert_eq!(
            sqlx::Row::try_get::<Option<Uuid>, _>(row, "app_id").unwrap(),
            None
        );
        assert_eq!(
            sqlx::Row::try_get::<String, _>(row, "operation").unwrap(),
            "email"
        );
        assert_eq!(
            sqlx::Row::try_get::<String, _>(row, "dimension").unwrap(),
            "items"
        );
        assert_eq!(sqlx::Row::try_get::<f64, _>(row, "amount").unwrap(), 1.0);
        assert!(!sqlx::Row::try_get::<bool, _>(row, "billable").unwrap());
        assert_eq!(
            sqlx::Row::try_get::<String, _>(row, "overhead_cause").unwrap(),
            "email"
        );
        assert_eq!(
            sqlx::Row::try_get::<Option<Uuid>, _>(row, "resource_id").unwrap(),
            Some(tenant.0)
        );
        assert_eq!(
            sqlx::Row::try_get::<String, _>(row, "stage").unwrap(),
            "verify_email"
        );
    }

    // Price through the cost engine.
    let mut book = PriceBook::with_documented_aws();
    book.email.usd_per_message = Some(parse_decimal("0.01").unwrap());
    let engine = PricingEngine::new(book);
    store.generate_costs(&engine, None, None).await.unwrap();
    let costs = sqlx::query(
        "SELECT usage_record_id, category, billing_class, overhead_cause, admin_only, \
                quantity::text AS quantity, unit_price_usd::text AS unit_price, \
                raw_cost_usd::text AS raw, tenant_price_usd::text AS tenant_price \
         FROM cost_records WHERE category = 'email' ORDER BY id",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    let email_costs: Vec<_> = costs
        .into_iter()
        .filter(|row| {
            sqlx::Row::try_get::<i64, _>(row, "usage_record_id").is_ok_and(|usage_id| {
                usage.iter().any(|usage_row| {
                    sqlx::Row::try_get::<i64, _>(usage_row, "id").unwrap() == usage_id
                })
            })
        })
        .collect();
    assert_eq!(email_costs.len(), 2);
    for row in &email_costs {
        assert_eq!(
            sqlx::Row::try_get::<String, _>(row, "billing_class").unwrap(),
            "overhead"
        );
        assert_eq!(
            sqlx::Row::try_get::<String, _>(row, "overhead_cause").unwrap(),
            "email"
        );
        assert!(sqlx::Row::try_get::<bool, _>(row, "admin_only").unwrap());
        assert_eq!(
            parse_decimal(&sqlx::Row::try_get::<String, _>(row, "raw").unwrap()).unwrap(),
            parse_decimal("0.01").unwrap()
        );
        assert_eq!(
            parse_decimal(&sqlx::Row::try_get::<String, _>(row, "tenant_price").unwrap()).unwrap(),
            Decimal::ZERO
        );
    }

    let stats = store
        .email_delivery_stats(&EmailStatsFilter {
            tenant_id: Some(tenant),
            ..EmailStatsFilter::default()
        })
        .await
        .unwrap();
    let verify = stats
        .iter()
        .find(|row| row.message_type == "verify_email")
        .unwrap();
    assert_eq!(verify.total, 1);
    assert_eq!(verify.sent, 1);
    assert_eq!(verify.attempts, 2);
    assert_eq!(verify.cost_usd, parse_decimal("0.02").unwrap());
    let alert = stats
        .iter()
        .find(|row| row.message_type == "budget_alert")
        .unwrap();
    assert_eq!(alert.failed, 1);
    assert_eq!(alert.cost_usd, Decimal::ZERO);

    // Duplicate idempotency key does not enqueue twice.
    let mut duplicate = message(
        "cost-message-dup",
        Some(tenant),
        "verify_email",
        EmailPriority::Verification,
        &format!("dup-{}@example.com", suffix()),
    );
    duplicate.idempotency_key = format!("dup-key-{}", suffix());
    let first_id = store.enqueue_email(&duplicate).await.unwrap();
    duplicate.idempotency_key = duplicate.idempotency_key.clone();
    duplicate.subject = "changed".into();
    assert_eq!(store.enqueue_email(&duplicate).await.unwrap(), first_id);
}

#[tokio::test]
async fn bounce_and_complaint_events_block_addresses_until_cleared_and_match_message_ids() {
    let _guard = TEST_LOCK.lock().await;
    let store = clean_store().await;
    let tenant = TenantId::new();
    let address = format!("bounce-{}@example.com", suffix());
    let pending_address = format!("pending-bounce-{}@example.com", suffix());
    let id = store
        .enqueue_email(&message(
            "bounce-sent",
            Some(tenant),
            "verify_email",
            EmailPriority::Verification,
            &address,
        ))
        .await
        .unwrap();
    let claimed = store.claim_email_outbox(10).await.unwrap().unwrap();
    store
        .complete_email_send(id, claimed.attempts, "ses", "ses-message-bounce")
        .await
        .unwrap();
    let pending_id = store
        .enqueue_email(&message(
            "bounce-pending",
            Some(tenant),
            "verify_email",
            EmailPriority::Verification,
            &pending_address,
        ))
        .await
        .unwrap();
    // Bounce the pending address too by sending its event first; no send happened yet.
    store
        .record_email_provider_event(
            "bounce",
            Some("ses-unknown"),
            std::slice::from_ref(&pending_address),
        )
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT status FROM email_outbox WHERE id = $1")
            .bind(pending_id)
            .fetch_one(store.pool())
            .await
            .unwrap(),
        "blocked"
    );
    // Now the sent message's bounce matches its stored provider ID.
    store
        .record_email_provider_event(
            "bounce",
            Some("ses-message-bounce"),
            std::slice::from_ref(&address),
        )
        .await
        .unwrap();
    let event: Option<String> =
        sqlx::query_scalar("SELECT provider_event FROM email_outbox WHERE id = $1")
            .bind(id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(event.as_deref(), Some("bounce"));
    assert!(store.is_email_suppressed(&address).await.unwrap());
    let suppressed = store
        .enqueue_email(&message(
            "bounce-blocked",
            Some(tenant),
            "verify_email",
            EmailPriority::Verification,
            &address,
        ))
        .await;
    assert!(matches!(suppressed, Err(StoreError::Conflict(_))));

    let rows = store.list_email_suppressions().await.unwrap();
    let serialized = serde_json::to_string(
        &rows
            .iter()
            .map(|row| {
                json!({
                    "address_hash": row.address_hash,
                    "reason": row.reason,
                    "provider_message_id": row.provider_message_id,
                    "cleared_at": row.cleared_at,
                })
            })
            .collect::<Vec<_>>(),
    )
    .unwrap();
    assert!(!serialized.contains("example.com"));
    assert!(!serialized.contains("bounce-"));

    let complaint_address = format!("complaint-{}@example.com", suffix());
    store
        .record_email_provider_event("complaint", None, std::slice::from_ref(&complaint_address))
        .await
        .unwrap();
    assert!(store.is_email_suppressed(&complaint_address).await.unwrap());
    let reason: String =
        sqlx::query_scalar("SELECT reason FROM email_suppressions WHERE address_hash = $1")
            .bind(store.email_address_hash(&complaint_address).unwrap())
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(reason, "complaint");

    assert!(
        store
            .clear_email_suppression_for_address(&address)
            .await
            .unwrap()
    );
    assert!(!store.is_email_suppressed(&address).await.unwrap());
    assert!(
        !store
            .clear_email_suppression_for_address(&address)
            .await
            .unwrap()
    );
    let requeued = store
        .enqueue_email(&message(
            "bounce-cleared",
            Some(tenant),
            "verify_email",
            EmailPriority::Verification,
            &address,
        ))
        .await
        .unwrap();
    assert_ne!(requeued, id);
}

struct FakeSnsHttp {
    cert: String,
    confirmed: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl SnsHttp for FakeSnsHttp {
    async fn fetch_cert(&self, _url: &str) -> Result<String, String> {
        Ok(self.cert.clone())
    }

    async fn confirm_subscription(&self, url: &str) -> Result<(), String> {
        self.confirmed.lock().unwrap().push(url.to_owned());
        Ok(())
    }
}

fn sign_sns(canonical: &str) -> String {
    use rsa::pkcs1v15::SigningKey;
    use rsa::pkcs8::DecodePrivateKey;
    use rsa::signature::{SignatureEncoding, Signer};
    let key = rsa::PrivateKey::from_pkcs8_pem(KEY_PEM).unwrap();
    let signing_key = SigningKey::<sha2::Sha256>::new(key);
    let signature = signing_key.sign(canonical.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(signature.to_bytes())
}

fn notification_envelope(topic: &str, message: &Value) -> Value {
    let message_text = message.to_string();
    let message_id = format!("sns-{}", suffix());
    let timestamp = "2026-12-31T00:00:00Z";
    let canonical = format!("{message_text}\n{message_id}\n{timestamp}\n{topic}\nNotification\n");
    json!({
        "Type": "Notification",
        "MessageId": message_id,
        "TopicArn": topic,
        "Message": message_text,
        "Timestamp": timestamp,
        "SignatureVersion": "2",
        "Signature": sign_sns(&canonical),
        "SigningCertURL": "https://sns.us-east-1.amazonaws.com/SimpleNotificationService-test.pem",
    })
}

struct TestServer {
    store: Store,
    client: reqwest::Client,
    base: String,
    server: tokio::task::JoinHandle<()>,
    root: std::path::PathBuf,
}

async fn test_server(email: Option<Arc<EmailRuntime>>) -> TestServer {
    let store = store().await;
    sqlx::query("DELETE FROM email_outbox")
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM email_suppressions")
        .execute(store.pool())
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("sap-email-test-{}", suffix()));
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
        email,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, api::router(state)).await.unwrap();
    });
    TestServer {
        store,
        client: reqwest::Client::new(),
        base: format!("http://{address}"),
        server,
        root,
    }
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

fn ses_runtime_config(topic: Option<String>) -> EmailConfig {
    EmailConfig {
        backend: EmailBackendConfig::Ses(SesConfig {
            region: "us-east-1".into(),
            configuration_set: Some("sap".into()),
            notification_topic_arn: topic,
        }),
        from_address: "sap@example.com".into(),
        reply_to_address: None,
        rate_limit_per_second: 10,
        retention_seconds: 86_400,
        messages: Default::default(),
    }
}

fn sns_runtime(topic: &str, ack: &Arc<Mutex<Vec<String>>>) -> Arc<EmailRuntime> {
    let verifier = SnsVerifier::with_http(
        topic.into(),
        Arc::new(FakeSnsHttp {
            cert: CERT_PEM.into(),
            confirmed: ack.clone(),
        }),
    );
    Arc::new(EmailRuntime::with_backend(
        ses_runtime_config(Some(topic.into())),
        Arc::new(NoopBackend),
        Some(verifier),
    ))
}

#[tokio::test]
async fn ses_notifications_verify_signatures_before_trust_and_suppress_addresses() {
    let _guard = TEST_LOCK.lock().await;
    let topic = "arn:aws:sns:us-east-1:123456789012:sap-email-events";
    let confirmed = Arc::new(Mutex::new(Vec::new()));
    let test = test_server(Some(sns_runtime(topic, &confirmed))).await;
    let tenant = TenantId::new();
    let address = format!("sns-bounce-{}@example.com", suffix());
    let id = test
        .store
        .enqueue_email(&message(
            "sns-bounce",
            Some(tenant),
            "verify_email",
            EmailPriority::Verification,
            &address,
        ))
        .await
        .unwrap();
    let claimed = test.store.claim_email_outbox(10).await.unwrap().unwrap();
    test.store
        .complete_email_send(id, claimed.attempts, "ses", "ses-sns-message")
        .await
        .unwrap();

    let event = json!({
        "notificationType": "Bounce",
        "mail": {"messageId": "ses-sns-message", "destination": [address]},
        "bounce": {"bouncedRecipients": [{"emailAddress": address}]}
    });
    let envelope = notification_envelope(topic, &event);

    // Tampered signature/content is rejected and does not suppress the address.
    let mut tampered = envelope.clone();
    tampered["Message"] = json!(event.to_string().replace("Bounce", "Complaint"));
    let response = test
        .client
        .post(format!("{}/v1/email/ses/notifications", test.base))
        .json(&tampered)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    assert!(!test.store.is_email_suppressed(&address).await.unwrap());

    // Wrong topic is rejected.
    let wrong_topic = notification_envelope("arn:aws:sns:us-east-1:123456789012:other", &event);
    let response = test
        .client
        .post(format!("{}/v1/email/ses/notifications", test.base))
        .json(&wrong_topic)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);

    // Genuine verified bounce is trusted.
    let response = test
        .client
        .post(format!("{}/v1/email/ses/notifications", test.base))
        .json(&envelope)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 204);
    assert!(test.store.is_email_suppressed(&address).await.unwrap());
    let stats = test
        .store
        .email_delivery_stats(&EmailStatsFilter {
            tenant_id: Some(tenant),
            ..EmailStatsFilter::default()
        })
        .await
        .unwrap();
    assert_eq!(stats[0].bounced, 1);

    // Subscription confirmation is verified and confirmed only for the configured topic.
    let subscribe_url = "https://sns.us-east-1.amazonaws.com/?Action=ConfirmSubscription&Token=tok";
    let token = "token-value";
    let message_id = format!("sns-{}", suffix());
    let timestamp = "2026-12-31T00:00:00Z";
    let message_text = "You have chosen to subscribe";
    let canonical = format!(
        "{message_text}\n{message_id}\n{subscribe_url}\n{timestamp}\n{token}\n{topic}\nSubscriptionConfirmation\n"
    );
    let confirmation = json!({
        "Type": "SubscriptionConfirmation",
        "MessageId": message_id,
        "Token": token,
        "TopicArn": topic,
        "Message": message_text,
        "SubscribeURL": subscribe_url,
        "Timestamp": timestamp,
        "SignatureVersion": "2",
        "Signature": sign_sns(&canonical),
        "SigningCertURL": "https://sns.us-east-1.amazonaws.com/SimpleNotificationService-test.pem",
    });
    let response = test
        .client
        .post(format!("{}/v1/email/ses/notifications", test.base))
        .json(&confirmation)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(confirmed.lock().unwrap().as_slice(), [subscribe_url]);
    test.server.abort();
    let _ = tokio::fs::remove_dir_all(test.root).await;
}

#[tokio::test]
async fn admin_email_stats_suppression_scopes_privacy_and_disabled_errors() {
    let _guard = TEST_LOCK.lock().await;
    let topic = "arn:aws:sns:us-east-1:123456789012:sap-email-events";
    let confirmed = Arc::new(Mutex::new(Vec::new()));
    let test = test_server(Some(sns_runtime(topic, &confirmed))).await;
    let tenant = TenantId::new();
    let address = format!("admin-privacy-{}@example.com", suffix());
    let id = test
        .store
        .enqueue_email(&message(
            "admin-stats",
            Some(tenant),
            "verify_email",
            EmailPriority::Verification,
            &address,
        ))
        .await
        .unwrap();
    let claimed = test.store.claim_email_outbox(10).await.unwrap().unwrap();
    test.store
        .complete_email_send(id, claimed.attempts, "ses", "ses-admin-message")
        .await
        .unwrap();
    let mut book = PriceBook::with_documented_aws();
    book.email.usd_per_message = Some(parse_decimal("0.05").unwrap());
    test.store
        .generate_costs(&PricingEngine::new(book), None, None)
        .await
        .unwrap();
    test.store
        .record_email_provider_event(
            "complaint",
            Some("ses-admin-message"),
            std::slice::from_ref(&address),
        )
        .await
        .unwrap();

    let admin = sap_server::admin::bootstrap_sysadmin(&test.store)
        .await
        .unwrap();
    let credential = |scopes: Vec<&'static str>| {
        let client = test.client.clone();
        let base = test.base.clone();
        let admin = admin.clone();
        async move {
            let value: Value = client
                .post(format!("{base}/v1/admin/credentials"))
                .bearer_auth(admin)
                .json(&json!({"scopes": scopes}))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            value["key"].as_str().unwrap().to_owned()
        }
    };
    let read_key = credential(vec!["read_only"]).await;
    let billing_key = credential(vec!["billing"]).await;
    let settings_key = credential(vec!["settings"]).await;

    for key in [&read_key, &billing_key] {
        let response = test
            .client
            .get(format!(
                "{}/v1/admin/email/stats?tenant_id={}",
                test.base, tenant.0
            ))
            .bearer_auth(key)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let value: Value = response.json().await.unwrap();
        assert_eq!(value["configured"], true);
        assert_eq!(value["backend"], "ses");
        let rows = value["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["message_type"], "verify_email");
        assert_eq!(rows[0]["tenant_id"], tenant.0.to_string());
        assert_eq!(rows[0]["sent"], 1);
        assert_eq!(rows[0]["complained"], 1);
        assert_eq!(rows[0]["cost_usd"], "0.05");
        let text = value.to_string();
        assert!(!text.to_ascii_lowercase().contains("example.com"));
        assert!(!text.contains(&address));
    }
    let forbidden = test
        .client
        .get(format!("{}/v1/admin/email/stats", test.base))
        .bearer_auth(&settings_key)
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden.status(), 403);

    let response = test
        .client
        .get(format!("{}/v1/admin/email/suppressions", test.base))
        .bearer_auth(&billing_key)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let value: Value = response.json().await.unwrap();
    let text = value.to_string();
    assert!(!text.contains(&address));
    let hash = value["suppressions"][0]["address_hash"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(hash.len(), 64);
    // Billing scope can read but not clear; settings scope can clear and audits it.
    let denied = test
        .client
        .delete(format!("{}/v1/admin/email/suppressions/{hash}", test.base))
        .bearer_auth(&billing_key)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);
    let cleared = test
        .client
        .delete(format!("{}/v1/admin/email/suppressions/{hash}", test.base))
        .bearer_auth(&settings_key)
        .send()
        .await
        .unwrap();
    assert_eq!(cleared.status(), 200);
    assert!(!test.store.is_email_suppressed(&address).await.unwrap());
    let audit_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM admin_audit WHERE action = 'email.suppression.clear' \
           AND target_id = $1",
    )
    .bind(&hash)
    .fetch_one(test.store.pool())
    .await
    .unwrap();
    assert_eq!(audit_count, 1);
    test.server.abort();
    let _ = tokio::fs::remove_dir_all(test.root).await;

    // Email off: stats still work with configured=false; SES webhook says how to turn it on.
    let off = test_server(None).await;
    let admin = sap_server::admin::bootstrap_sysadmin(&off.store)
        .await
        .unwrap();
    let value: Value = off
        .client
        .get(format!("{}/v1/admin/email/stats", off.base))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(value["configured"], false);
    assert!(value["backend"].is_null());
    let response = off
        .client
        .post(format!("{}/v1/email/ses/notifications", off.base))
        .json(&json!({"Type": "Notification"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 503);
    let text = response.text().await.unwrap();
    assert!(text.contains("email is not configured"));
    off.server.abort();
    let _ = tokio::fs::remove_dir_all(off.root).await;
}

#[tokio::test]
async fn enqueue_email_tx_rolls_back_with_the_causing_event_and_test_mail_delivers() {
    let _guard = TEST_LOCK.lock().await;
    let store = clean_store().await;
    let tenant = TenantId::new();
    let message = message(
        "tx-rollback",
        Some(tenant),
        "verify_email",
        EmailPriority::Verification,
        &format!("rollback-{}@example.com", suffix()),
    );
    let mut tx = store.pool().begin().await.unwrap();
    let _ = store.enqueue_email_tx(&mut tx, &message).await.unwrap();
    tx.rollback().await.unwrap();
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM email_outbox WHERE idempotency_key = $1")
            .bind(&message.idempotency_key)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(count, 0);

    // Test-mail helper queues, delivers once, and records the admin-only usage.
    let runtime = EmailRuntime::with_backend(
        EmailConfig {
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
            messages: Default::default(),
        },
        Arc::new(NoopBackend),
        None,
    );
    let result = sap_server::email::send_test_email(
        &store,
        &runtime,
        &format!("test-{}@example.com", suffix()),
        Some(tenant),
    )
    .await
    .unwrap();
    let status: String = sqlx::query_scalar("SELECT status FROM email_outbox WHERE id = $1")
        .bind(result.id)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(status, "sent");
    let usage: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM usage_records WHERE operation = 'email' \
           AND idempotency_key LIKE $1",
    )
    .bind(format!("email:{}:attempt:%", result.id))
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(usage, 1);
}
