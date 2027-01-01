use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rust_decimal::Decimal;
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::TenantId;
use sap_domain::cost::parse_decimal;
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, all_scopes};
use sap_store::Store;
use serde_json::{Value, json};
use uuid::Uuid;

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
    let root = std::env::temp_dir().join(format!("sap-spend-test-{}", uuid::Uuid::new_v4()));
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
        email: None,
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

    async fn create_tenant_key(&self, admin: &str, tenant: &str, scopes: &[&str]) -> String {
        let key: Value = self
            .client
            .post(format!("{}/v1/admin/tenants/{tenant}/keys", self.base))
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

    async fn cleanup(self) {
        self.server.abort();
        let _ = tokio::fs::remove_dir_all(self.root).await;
    }
}

fn dec(value: &str) -> Decimal {
    parse_decimal(value).unwrap()
}

async fn reset_spend_defaults(store: &Store) {
    store
        .set_spend_defaults(
            &sap_store::SpendDefaultsInput {
                admin_limit_usd: None,
                tenant_limit_usd: None,
                period_unit: sap_domain::ResetUnit::Month,
                period_length: 1,
                period_start_date: chrono::NaiveDate::from_ymd_opt(2000, 1, 1).unwrap(),
                alert_amounts_usd: None,
                apply_to_existing: false,
            },
            chrono::Utc::now(),
        )
        .await
        .unwrap();
}

#[allow(clippy::too_many_arguments)]
async fn insert_cost_record(
    store: &Store,
    tenant: TenantId,
    raw: &str,
    markup: &str,
    tenant_price: &str,
    admin_only: bool,
    billing_class: &str,
    overhead_cause: Option<&str>,
    occurred_at: Option<&str>,
) {
    sqlx::query(
        "WITH ts AS (SELECT COALESCE($10::timestamptz, now()) AS at) \
         INSERT INTO cost_records \
         (idempotency_key, occurred_at, hour_bucket, day_bucket, tenant_id, operation, \
          dimension, category, billing_class, overhead_cause, admin_only, quantity, unit, \
          unit_price_usd, raw_cost_usd, markup_percent, markup_usd, tenant_price_usd, \
          price_source, priced, unpriced_reason) \
         SELECT $1, ts.at, \
                date_trunc('hour', ts.at AT TIME ZONE 'UTC') AT TIME ZONE 'UTC', \
                date_trunc('day', ts.at AT TIME ZONE 'UTC') AT TIME ZONE 'UTC', \
                $2, 'test', 'items', 'external_service', $3, $4, $5, 1, 'item', \
                $6::numeric, $7::numeric, 0, $8::numeric, $9::numeric, \
                'operator_override', true, NULL \
         FROM ts",
    )
    .bind(format!("spend-test:{}", Uuid::new_v4()))
    .bind(tenant.0)
    .bind(billing_class)
    .bind(overhead_cause)
    .bind(admin_only)
    .bind(raw)
    .bind(raw)
    .bind(markup)
    .bind(tenant_price)
    .bind(occurred_at)
    .execute(store.pool())
    .await
    .unwrap();
}

async fn insert_missing_price_cost_record(store: &Store, tenant: TenantId) {
    sqlx::query(
        "INSERT INTO cost_records \
         (idempotency_key, occurred_at, hour_bucket, day_bucket, tenant_id, operation, \
          dimension, category, billing_class, admin_only, quantity, unit, unit_price_usd, \
          raw_cost_usd, markup_percent, markup_usd, tenant_price_usd, price_source, priced, \
          unpriced_reason) \
         VALUES ($1, now(), date_trunc('hour', now()), date_trunc('day', now()), $2, \
          'embed', 'audio_seconds', 'external_service', 'attributed', false, 1, 'second', \
          0, 0, 0, 0, 0, 'unpriced', false, 'missing price')",
    )
    .bind(format!("spend-missing:{}", Uuid::new_v4()))
    .bind(tenant.0)
    .execute(store.pool())
    .await
    .unwrap();
}

#[tokio::test]
async fn limits_defaults_bounds_unlimited_audit_and_webhook_events() {
    let test = setup(424280).await;
    reset_spend_defaults(&test.store).await;
    let admin = test.admin_key().await;
    let suffix = Uuid::new_v4().simple().to_string();

    // Out of box defaults: no limits and monthly from day 1.
    let defaults: Value = test
        .client
        .get(format!("{}/v1/admin/spend-defaults", test.base))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(defaults["admin_limit_usd"].is_null());
    assert!(defaults["tenant_limit_usd"].is_null());
    assert_eq!(defaults["period_unit"], "month");
    assert_eq!(defaults["period_length"], 1);

    let tenant = test.create_tenant(&admin, &format!("spend-{suffix}")).await;
    let tenant_id = TenantId(tenant.parse().unwrap());
    let _app = test
        .create_app(&admin, &tenant, &format!("spend-app-{suffix}"))
        .await;
    let tenant_key = test
        .create_tenant_key(&admin, &tenant, &["usage:read", "limits:manage"])
        .await;
    let read_only_key = test
        .create_tenant_key(&admin, &tenant, &["usage:read"])
        .await;

    let status: Value = test
        .client
        .get(format!("{}/v1/spend-limit", test.base))
        .bearer_auth(&tenant_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["effective_limit_usd"], Value::Null);
    assert_eq!(status["current_spend_usd"], "0");
    assert_eq!(status["period"]["unit"], "month");
    assert_eq!(status["period"]["length"], 1);
    assert!(
        status["period"]["start_date"]
            .as_str()
            .unwrap()
            .ends_with("-01")
    );
    assert!(
        status["period"]["next_reset_at"]
            .as_str()
            .unwrap()
            .ends_with('Z')
    );

    // Admin sets maximum 10, tenant sets 7 -> lower (7) applies.
    let admin_set: Value = test
        .client
        .put(format!(
            "{}/v1/admin/tenants/{tenant}/spend-limit",
            test.base
        ))
        .bearer_auth(&admin)
        .json(&json!({"limit_usd": "10"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(admin_set["effective_limit_usd"], "10");
    let tenant_set: Value = test
        .client
        .put(format!("{}/v1/spend-limit", test.base))
        .bearer_auth(&tenant_key)
        .json(&json!({"limit_usd": "7"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tenant_set["tenant_limit_usd"], "7");
    assert_eq!(tenant_set["effective_limit_usd"], "7");

    // Tenant cannot exceed the admin maximum.
    let over = test
        .client
        .put(format!("{}/v1/spend-limit", test.base))
        .bearer_auth(&tenant_key)
        .json(&json!({"limit_usd": "11"}))
        .send()
        .await
        .unwrap();
    assert_eq!(over.status(), 400);

    // Scope/role isolation.
    let denied_write = test
        .client
        .put(format!("{}/v1/spend-limit", test.base))
        .bearer_auth(&read_only_key)
        .json(&json!({"limit_usd": "5"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied_write.status(), 403);
    let app_key = test
        .create_app(&admin, &tenant, &format!("spend-app2-{suffix}"))
        .await
        .1;
    let app_denied = test
        .client
        .get(format!("{}/v1/spend-limit", test.base))
        .bearer_auth(&app_key)
        .send()
        .await
        .unwrap();
    assert_eq!(app_denied.status(), 403);
    let tenant_admin_denied = test
        .client
        .get(format!(
            "{}/v1/admin/tenants/{tenant}/spend-limit",
            test.base
        ))
        .bearer_auth(&tenant_key)
        .send()
        .await
        .unwrap();
    assert_eq!(tenant_admin_denied.status(), 403);

    // Active webhook endpoint receives tenant spend events.
    let app_id: Uuid =
        sqlx::query_scalar("SELECT id FROM apps WHERE tenant_id = $1 ORDER BY created_at LIMIT 1")
            .bind(tenant_id.0)
            .fetch_one(test.store.pool())
            .await
            .unwrap();
    sqlx::query(
        "INSERT INTO webhook_endpoints \
         (id, tenant_id, app_id, url, event_types, status) \
         VALUES ($1, $2, $3, 'https://example.com/hook', \
                 ARRAY['spend.limit.updated','spend.period.updated'], 'active')",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id.0)
    .bind(app_id)
    .execute(test.store.pool())
    .await
    .unwrap();

    // Lowering admin max below tenant self-limit: admin value applies.
    let lowered: Value = test
        .client
        .put(format!(
            "{}/v1/admin/tenants/{tenant}/spend-limit",
            test.base
        ))
        .bearer_auth(&admin)
        .json(&json!({"limit_usd": "4"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(lowered["tenant_limit_usd"], "7");
    assert_eq!(lowered["effective_limit_usd"], "4");
    let event_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM webhook_events \
         WHERE tenant_id = $1 AND app_id IS NULL AND event_type = 'spend.limit.updated'",
    )
    .bind(tenant_id.0)
    .fetch_one(test.store.pool())
    .await
    .unwrap();
    assert!(
        event_count >= 3,
        "expected tenant events, got {event_count}"
    );
    let delivery_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM webhook_deliveries d \
         JOIN webhook_endpoints e ON e.id = d.endpoint_id \
         WHERE e.tenant_id = $1",
    )
    .bind(tenant_id.0)
    .fetch_one(test.store.pool())
    .await
    .unwrap();
    assert!(delivery_count >= 1);

    // Explicit unlimited removes limits; tenant delete returns 200 and clears self-limit.
    let removed: Value = test
        .client
        .put(format!(
            "{}/v1/admin/tenants/{tenant}/spend-limit",
            test.base
        ))
        .bearer_auth(&admin)
        .json(&json!({"limit_usd": null}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(removed["admin_limit_usd"].is_null());
    assert_eq!(removed["effective_limit_usd"], "7");
    let cleared: Value = test
        .client
        .delete(format!("{}/v1/spend-limit", test.base))
        .bearer_auth(&tenant_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(cleared["effective_limit_usd"].is_null());

    // Audit records cover admin and tenant changes.
    let actions: Vec<String> =
        sqlx::query_scalar("SELECT action FROM admin_audit WHERE tenant_id = $1 ORDER BY id")
            .bind(tenant_id.0)
            .fetch_all(test.store.pool())
            .await
            .unwrap();
    assert!(
        actions
            .iter()
            .any(|action| action == "spend.admin_limit.set")
    );
    assert!(
        actions
            .iter()
            .any(|action| action == "spend.tenant_limit.set")
    );
    assert!(
        actions
            .iter()
            .any(|action| action == "spend.tenant_limit.remove")
    );

    // Defaults snapshot for new tenants; changing defaults does not alter existing tenants.
    let defaults_update: Value = test
        .client
        .put(format!("{}/v1/admin/spend-defaults", test.base))
        .bearer_auth(&admin)
        .json(&json!({
            "admin_limit_usd": "5",
            "tenant_limit_usd": "2",
            "period_unit": "week",
            "period_length": 2,
            "period_start_date": "2026-01-01",
            "apply_to_existing": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(defaults_update["admin_limit_usd"], "5");
    let existing: Value = test
        .client
        .get(format!(
            "{}/v1/admin/tenants/{tenant}/spend-limit",
            test.base
        ))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(existing["effective_limit_usd"].is_null());
    let new_tenant = test
        .create_tenant(&admin, &format!("spend-new-{suffix}"))
        .await;
    let new_status: Value = test
        .client
        .get(format!(
            "{}/v1/admin/tenants/{new_tenant}/spend-limit",
            test.base
        ))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(new_status["admin_limit_usd"], "5");
    assert_eq!(new_status["tenant_limit_usd"], "2");
    assert_eq!(new_status["effective_limit_usd"], "2");
    assert_eq!(new_status["period"]["unit"], "week");
    assert_eq!(new_status["period"]["length"], 2);
    // Apply to existing when explicitly requested.
    test.client
        .put(format!("{}/v1/admin/spend-defaults", test.base))
        .bearer_auth(&admin)
        .json(&json!({
            "admin_limit_usd": "6",
            "tenant_limit_usd": "3",
            "period_unit": "week",
            "period_length": 2,
            "apply_to_existing": true
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let updated_existing: Value = test
        .client
        .get(format!(
            "{}/v1/admin/tenants/{tenant}/spend-limit",
            test.base
        ))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated_existing["admin_limit_usd"], "6");
    assert_eq!(updated_existing["tenant_limit_usd"], "3");

    test.cleanup().await;
}

#[tokio::test]
async fn spend_counts_tenant_price_excludes_overhead_and_missing_prices() {
    let test = setup(424280).await;
    let admin = test.admin_key().await;
    let suffix = Uuid::new_v4().simple().to_string();
    let tenant = test
        .create_tenant(&admin, &format!("spend-count-{suffix}"))
        .await;
    let tenant_id = TenantId(tenant.parse().unwrap());
    test.client
        .put(format!(
            "{}/v1/admin/tenants/{tenant}/spend-limit",
            test.base
        ))
        .bearer_auth(&admin)
        .json(&json!({"limit_usd": "100"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // Tenant price includes markup.
    insert_cost_record(
        &test.store,
        tenant_id,
        "10",
        "2.5",
        "12.5",
        false,
        "attributed",
        None,
        None,
    )
    .await;
    // Overhead, idle, and email never count.
    insert_cost_record(
        &test.store,
        tenant_id,
        "50",
        "0",
        "0",
        true,
        "overhead",
        Some("failed_attempt"),
        None,
    )
    .await;
    insert_cost_record(
        &test.store,
        tenant_id,
        "50",
        "0",
        "0",
        true,
        "overhead",
        Some("email"),
        None,
    )
    .await;
    insert_cost_record(
        &test.store,
        tenant_id,
        "50",
        "0",
        "0",
        true,
        "idle",
        None,
        None,
    )
    .await;
    insert_missing_price_cost_record(&test.store, tenant_id).await;

    let status = test.store.tenant_spend_status(tenant_id).await.unwrap();
    assert_eq!(status.current_spend_usd, dec("12.5"));
    assert!(status.reserved_spend_usd == dec("0"));

    // Missing price work never triggers a limit (expected cost is $0).
    sqlx::query("DELETE FROM cost_price_overrides WHERE scope_kind = 'operation' AND scope_key = 'transcribe'")
        .execute(test.store.pool())
        .await
        .unwrap();
    let missing_tenant = test
        .create_tenant(&admin, &format!("spend-missing-{suffix}"))
        .await;
    test.client
        .put(format!(
            "{}/v1/admin/tenants/{missing_tenant}/spend-limit",
            test.base
        ))
        .bearer_auth(&admin)
        .json(&json!({"limit_usd": "0.01"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let (_, app_key) = test
        .create_app(
            &admin,
            &missing_tenant,
            &format!("spend-missing-app-{suffix}"),
        )
        .await;
    let uploaded = test
        .client
        .post(format!("{}/v1/audio?destination=local", test.base))
        .bearer_auth(&app_key)
        .header("content-type", "audio/wav")
        .body(vec![0_u8; 64_000])
        .send()
        .await
        .unwrap();
    assert_eq!(uploaded.status(), 200);
    let uploaded: Value = uploaded.json().await.unwrap();
    let job = test
        .client
        .post(format!("{}/v1/jobs", test.base))
        .bearer_auth(&app_key)
        .json(&json!({"audio_id": uploaded["id"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        job.status(),
        200,
        "unpriced work should not trigger a limit"
    );
    test.cleanup().await;
}

#[tokio::test]
async fn periods_schedule_partway_resets_crossing_and_immediate_start() {
    let test = setup(424280).await;
    reset_spend_defaults(&test.store).await;
    let admin = test.admin_key().await;
    let suffix = Uuid::new_v4().simple().to_string();
    let tenant = test
        .create_tenant(&admin, &format!("spend-period-{suffix}"))
        .await;
    let tenant_id = TenantId(tenant.parse().unwrap());
    // Insert old-period spend and set a current period starting 2026-01-31 with next reset 2026-02-28.
    insert_cost_record(
        &test.store,
        tenant_id,
        "10",
        "0",
        "10",
        false,
        "attributed",
        None,
        Some("2026-01-31T12:00:00Z"),
    )
    .await;

    // Change period scheduled for next reset: current period unchanged until boundary.
    let scheduled: Value = test
        .client
        .put(format!(
            "{}/v1/admin/tenants/{tenant}/spend-period",
            test.base
        ))
        .bearer_auth(&admin)
        .json(&json!({"unit": "month", "length": 1, "start_date": "2026-01-31"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(scheduled["pending_period"].is_object());
    assert_eq!(scheduled["period"]["unit"], "month");

    // Start a new period now resets current spend and clears pending change.
    let started: Value = test
        .client
        .put(format!(
            "{}/v1/admin/tenants/{tenant}/spend-period",
            test.base
        ))
        .bearer_auth(&admin)
        .json(&json!({
            "unit": "day",
            "length": 10,
            "start_new_period_now": true,
            "reason": "operator reset"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(started["period"]["unit"], "day");
    assert_eq!(started["period"]["length"], 10);
    assert!(started["pending_period"].is_null());
    assert_eq!(started["current_spend_usd"], "0");

    // Simulate multiple periods crossing: push stored period into the past and refresh.
    let now = chrono::Utc::now();
    let today = now.date_naive();
    let old_start = (today - chrono::Duration::days(15))
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc();
    let old_next = (today - chrono::Duration::days(5))
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc();
    sqlx::query(
        "UPDATE tenant_spend_limits SET period_start = $2::timestamptz, \
                next_reset_at = $3::timestamptz WHERE tenant_id = $1",
    )
    .bind(tenant_id.0)
    .bind(old_start.to_rfc3339())
    .bind(old_next.to_rfc3339())
    .execute(test.store.pool())
    .await
    .unwrap();
    insert_cost_record(
        &test.store,
        tenant_id,
        "9",
        "0",
        "9",
        false,
        "attributed",
        None,
        Some(&old_start.to_rfc3339()),
    )
    .await;
    let status = test.store.tenant_spend_status(tenant_id).await.unwrap();
    assert!(status.record.period_start >= old_next);
    assert!(status.record.next_reset_at > now);
    assert_eq!(status.current_spend_usd, dec("0"));

    let actions: Vec<String> =
        sqlx::query_scalar("SELECT action FROM admin_audit WHERE tenant_id = $1 ORDER BY id")
            .bind(tenant_id.0)
            .fetch_all(test.store.pool())
            .await
            .unwrap();
    assert!(actions.iter().any(|action| action == "spend.period.set"));
    test.cleanup().await;
}

#[tokio::test]
async fn exceeded_work_error_shape_concurrency_raise_remove_and_read_delete() {
    let test = setup(424280).await;
    reset_spend_defaults(&test.store).await;
    sqlx::query("DELETE FROM cost_price_overrides WHERE scope_kind = 'operation' AND scope_key = 'transcribe'")
        .execute(test.store.pool())
        .await
        .unwrap();
    let admin = test.admin_key().await;
    let actor = test
        .store
        .create_global_principal("sysadmin")
        .await
        .unwrap();
    let suffix = Uuid::new_v4().simple().to_string();
    let tenant = test
        .create_tenant(&admin, &format!("spend-work-{suffix}"))
        .await;
    let tenant_id = TenantId(tenant.parse().unwrap());
    let (_, app_key) = test
        .create_app(&admin, &tenant, &format!("spend-work-app-{suffix}"))
        .await;
    let tenant_key = test
        .create_tenant_key(&admin, &tenant, &["usage:read", "limits:manage"])
        .await;
    test.store
        .set_cost_price_override(
            actor,
            "operation",
            "transcribe",
            "audio_seconds",
            dec("1"),
            None,
            "test transcribe price",
        )
        .await
        .unwrap();
    test.store
        .set_tenant_markup(actor, tenant_id, dec("10"), None, "test markup")
        .await
        .unwrap();
    test.client
        .put(format!(
            "{}/v1/admin/tenants/{tenant}/spend-limit",
            test.base
        ))
        .bearer_auth(&admin)
        .json(&json!({"limit_usd": "2.5"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // 64 kB WAV estimates to 2 seconds = $2.20 with markup.
    let uploaded: Value = test
        .client
        .post(format!("{}/v1/audio?destination=local", test.base))
        .bearer_auth(&app_key)
        .header("content-type", "audio/wav")
        .body(vec![0_u8; 64_000])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let audio_id = uploaded["id"].as_str().unwrap().to_owned();
    let recording_id = uploaded["recording_id"].as_str().unwrap().to_owned();

    // Two concurrent starts: exactly one reserves the budget, the other is refused.
    let client = test.client.clone();
    let base = test.base.clone();
    let key = app_key.clone();
    let audio_a = audio_id.clone();
    let audio_b = audio_id.clone();
    let first = tokio::spawn(async move {
        client
            .post(format!("{base}/v1/jobs"))
            .bearer_auth(key)
            .json(&json!({"audio_id": audio_a}))
            .send()
            .await
            .unwrap()
    });
    let client = test.client.clone();
    let base = test.base.clone();
    let key = app_key.clone();
    let second = tokio::spawn(async move {
        client
            .post(format!("{base}/v1/jobs"))
            .bearer_auth(key)
            .json(&json!({"audio_id": audio_b}))
            .send()
            .await
            .unwrap()
    });
    let statuses = vec![first.await.unwrap(), second.await.unwrap()];
    let accepted = statuses
        .iter()
        .filter(|response| response.status() == 200)
        .count();
    assert_eq!(accepted, 1, "limit must hold for concurrent starts");
    let refused = statuses
        .into_iter()
        .find(|response| response.status() == 402)
        .unwrap();
    let body: Value = refused.json().await.unwrap();
    assert_eq!(body["error"], "spend_limit_exceeded");
    let reset_at = body["reset_at"].as_str().unwrap().to_owned();

    let current: Value = test
        .client
        .get(format!("{}/v1/spend-limit", test.base))
        .bearer_auth(&tenant_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(current["period"]["next_reset_at"], reset_at);
    assert_eq!(current["reserved_spend_usd"], "2.2");

    // Read and delete data still work while blocked.
    let read_audio = test
        .client
        .get(format!("{}/v1/recordings/{recording_id}", test.base))
        .bearer_auth(&app_key)
        .send()
        .await
        .unwrap();
    assert_eq!(read_audio.status(), 200);
    let deleted = test
        .client
        .delete(format!("{}/v1/recordings/{recording_id}", test.base))
        .bearer_auth(&app_key)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), 204);

    // Raising the admin limit takes effect without a restart.
    test.client
        .put(format!(
            "{}/v1/admin/tenants/{tenant}/spend-limit",
            test.base
        ))
        .bearer_auth(&admin)
        .json(&json!({"limit_usd": "10"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let uploaded_after_raise: Value = test
        .client
        .post(format!("{}/v1/audio?destination=local", test.base))
        .bearer_auth(&app_key)
        .header("content-type", "audio/wav")
        .body(vec![0_u8; 64_000])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let accepted_after_raise = test
        .client
        .post(format!("{}/v1/jobs", test.base))
        .bearer_auth(&app_key)
        .json(&json!({"audio_id": uploaded_after_raise["id"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(accepted_after_raise.status(), 200);

    // Removing the admin limit makes it unlimited immediately.
    test.client
        .put(format!(
            "{}/v1/admin/tenants/{tenant}/spend-limit",
            test.base
        ))
        .bearer_auth(&admin)
        .json(&json!({"limit_usd": null}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let current: Value = test
        .client
        .get(format!("{}/v1/spend-limit", test.base))
        .bearer_auth(&tenant_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(current["effective_limit_usd"], Value::Null);

    // Limit met by actual spend refuses new work with reset time.
    insert_cost_record(
        &test.store,
        tenant_id,
        "20",
        "0",
        "20",
        false,
        "attributed",
        None,
        None,
    )
    .await;
    test.client
        .put(format!(
            "{}/v1/admin/tenants/{tenant}/spend-limit",
            test.base
        ))
        .bearer_auth(&admin)
        .json(&json!({"limit_usd": "5"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let blocked = test
        .client
        .post(format!("{}/v1/jobs", test.base))
        .bearer_auth(&app_key)
        .json(&json!({"audio_id": uploaded_after_raise["id"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), 402);
    let blocked_body: Value = blocked.json().await.unwrap();
    assert_eq!(blocked_body["error"], "spend_limit_exceeded");
    assert!(blocked_body["reset_at"].is_string());

    sqlx::query("DELETE FROM cost_price_overrides WHERE scope_kind = 'operation' AND scope_key = 'transcribe'")
        .execute(test.store.pool())
        .await
        .unwrap();
    test.cleanup().await;
}

#[tokio::test]
async fn live_session_warns_then_closes_cleanly_and_keeps_audio() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424280)")
        .execute(&mut *db_lock)
        .await
        .unwrap();
    let auth = AuthService::for_local_tests(store.clone()).await.unwrap();
    let root = std::env::temp_dir().join(format!("sap-spend-live-{}", Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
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
        scheduling: Default::default(),
        email: None,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server =
        tokio::spawn(async move { axum::serve(listener, api::router(state)).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{address}");
    let local_tenant = sap_domain::TenantId(Uuid::from_u128(1));
    sqlx::query("DELETE FROM cost_records WHERE tenant_id = $1")
        .bind(local_tenant.0)
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM quota_reservations WHERE tenant_id = $1")
        .bind(local_tenant.0)
        .execute(store.pool())
        .await
        .unwrap();
    store
        .set_admin_spend_limit(local_tenant, None)
        .await
        .unwrap();

    let created: Value = client
        .post(format!("{base}/v1/sessions"))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let session_id: Uuid = created["id"].as_str().unwrap().parse().unwrap();
    let recording_id = created["recording_id"].as_str().unwrap().to_owned();
    store
        .set_admin_spend_limit(local_tenant, Some(dec("1")))
        .await
        .unwrap();

    let (mut socket, _) =
        tokio_tungstenite::connect_async(format!("ws://{address}/v1/sessions/{session_id}/stream"))
            .await
            .unwrap();
    // Consume initial snapshot.
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let tokio_tungstenite::tungstenite::Message::Text(text) = message {
            let value: Value = serde_json::from_str(&text).unwrap();
            if value["type"] == "snapshot" {
                break;
            }
        }
    }
    // Upload one valid chunk while accepted.
    let frame = sap_server::upload::encode_chunk(0, 0, 0, b"test");
    socket
        .send(tokio_tungstenite::tungstenite::Message::Binary(
            frame.into(),
        ))
        .await
        .unwrap();
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let tokio_tungstenite::tungstenite::Message::Text(text) = message {
            let value: Value = serde_json::from_str(&text).unwrap();
            if value["type"] == "chunk_ack" {
                break;
            }
        }
    }
    // Cross the limit; the socket receives a short warning and then closes cleanly.
    insert_cost_record(
        &store,
        local_tenant,
        "2",
        "0",
        "2",
        false,
        "attributed",
        None,
        None,
    )
    .await;
    let mut saw_warning = false;
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        match message {
            tokio_tungstenite::tungstenite::Message::Text(text) => {
                let value: Value = serde_json::from_str(&text).unwrap();
                if value["type"] == "warning" && value["code"] == "spend_limit_exceeded" {
                    assert!(value["reset_at"].is_string());
                    saw_warning = true;
                }
            }
            tokio_tungstenite::tungstenite::Message::Close(_) => break,
            _ => {}
        }
    }
    assert!(saw_warning);
    let chunks = store
        .list_session_chunks(
            sap_server::auth::LOCAL_OWNER,
            sap_domain::SessionId(session_id),
        )
        .await
        .unwrap();
    assert!(!chunks.is_empty(), "audio chunks are kept after close");
    // Reading data still works.
    let read = client
        .get(format!("{base}/v1/recordings/{recording_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), 200);
    sqlx::query("DELETE FROM cost_records WHERE tenant_id = $1")
        .bind(local_tenant.0)
        .execute(store.pool())
        .await
        .unwrap();
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}
