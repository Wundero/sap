use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::cost::{PriceBook, PricingEngine, parse_decimal};
use sap_domain::{
    AppId, DraftMode, OverheadCause, RecordingSource, ResourceOwner, TenantId, UsageQuality,
    usage_dimensions,
};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService};
use sap_store::{MachineHeartbeatRecord, NewUsageRecord, Store};
use sap_telemetry::{Telemetry, TelemetryConfig, spec};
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
    let root = std::env::temp_dir().join(format!("sap-admin-reporting-{}", Uuid::new_v4()));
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

    async fn get(&self, path: &str, key: &str) -> reqwest::Response {
        self.client
            .get(format!("{}{path}", self.base))
            .bearer_auth(key)
            .send()
            .await
            .unwrap()
    }

    async fn json(&self, path: &str, key: &str) -> Value {
        let response = self.get(path, key).await;
        let status = response.status();
        let text = response.text().await.unwrap();
        assert!(status.is_success(), "GET {path} failed {status}: {text}");
        serde_json::from_str(&text).unwrap()
    }

    async fn cleanup(self) {
        self.server.abort();
        let _ = tokio::fs::remove_dir_all(self.root).await;
    }
}

async fn owner(store: &Store, label: &str) -> (TenantId, AppId, ResourceOwner) {
    let suffix = Uuid::new_v4().simple().to_string();
    let tenant = TenantId::new();
    store
        .create_tenant(tenant, &format!("secret-tenant-{label}-{suffix}"))
        .await
        .unwrap();
    let app = AppId::new();
    store
        .create_app(app, tenant, &format!("Secret App Name {label} {suffix}"))
        .await
        .unwrap();
    (
        tenant,
        app,
        ResourceOwner {
            tenant_id: tenant,
            app_id: app,
        },
    )
}

fn dec(value: &str) -> rust_decimal::Decimal {
    parse_decimal(value).unwrap()
}

async fn record_heartbeat(store: &Store, machine: &str, at: &str, uptime: f64) {
    store
        .record_machine_heartbeat(&MachineHeartbeatRecord {
            machine_id: machine.into(),
            service_name: "sap-server".into(),
            service_role: "worker".into(),
            hostname: "secret-host".into(),
            instance_type: "g4dn.xlarge".into(),
            hardware: json!({
                "cpu_count": 4,
                "memory_total_bytes": 16_u64 * 1024 * 1024 * 1024,
                "gpus": [{"index": 0, "name": "T4", "memory_total_mb": 16384.0}]
            }),
            uptime_seconds: uptime,
            gpu_device_share: 1.0,
            observed_at: Some(at.into()),
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn admin_reporting_usage_costs_filters_grouping_csv_privacy_and_scopes() {
    let test = setup(424290).await;
    let legacy = test.admin_key().await;
    let (_read_id, read_key) = test.create_credential(&legacy, &["read_only"]).await;
    let (_billing_id, billing_key) = test.create_credential(&legacy, &["billing"]).await;
    let (_tenants_id, tenants_key) = test.create_credential(&legacy, &["tenants"]).await;
    let (_settings_id, settings_key) = test.create_credential(&legacy, &["settings"]).await;
    let (_full_id, full_key) = test.create_credential(&legacy, &["full"]).await;

    let (tenant, app, tenant_owner) = owner(&test.store, "a").await;
    let (other_tenant, _other_app, other_owner) = owner(&test.store, "b").await;
    let secret_user_ref = format!("patient-secret-{}@example.com", Uuid::new_v4());
    let alice = test
        .store
        .resolve_app_user(tenant_owner, &secret_user_ref)
        .await
        .unwrap();
    let bob = test
        .store
        .resolve_app_user(tenant_owner, "patient-secret-bob@example.com")
        .await
        .unwrap();
    let other_user = test
        .store
        .resolve_app_user(other_owner, &secret_user_ref)
        .await
        .unwrap();
    let session = test
        .store
        .create_session(
            tenant_owner,
            "local",
            DraftMode::Server,
            "audio/webm",
            json!({}),
        )
        .await
        .unwrap();
    let secret_title = format!("Secret Recording Title {}", Uuid::new_v4());
    let recording = test
        .store
        .create_recording(
            tenant_owner,
            session,
            RecordingSource::Upload,
            Some(&secret_title),
            None,
            None,
        )
        .await
        .unwrap();
    let recording_id = recording.0;
    let machine = format!("machine-a-{}", Uuid::new_v4().simple());
    let machine_unpriced = format!("machine-unpriced-{}", Uuid::new_v4().simple());

    record_heartbeat(&test.store, &machine, "2026-03-01T00:00:00Z", 100.0).await;
    record_heartbeat(&test.store, &machine, "2026-03-01T00:59:00Z", 3700.0).await;

    let actor = test
        .store
        .create_global_principal("sysadmin")
        .await
        .unwrap();
    test.store
        .set_tenant_markup(
            actor,
            tenant,
            dec("10"),
            Some("2026-02-01T00:00:00Z"),
            "standard",
        )
        .await
        .unwrap();

    let suffix = Uuid::new_v4().simple().to_string();
    let key = |name: &str| format!("{suffix}:{name}");
    // Audio-seconds usage across days, months, users, recordings and tenants.
    test.store
        .append_usage_record(
            &NewUsageRecord::new(
                tenant_owner,
                "transcribe",
                usage_dimensions::AUDIO_SECONDS,
                10.0,
                UsageQuality::Measured,
            )
            .key(key("usage-1"))
            .app_user_id(alice)
            .recording(recording_id)
            .model(Some("model-a".into()), Some("1.0.0".into()))
            .machine(&machine)
            .occurred_at("2026-03-01T00:10:00Z"),
        )
        .await
        .unwrap();
    test.store
        .append_usage_record(
            &NewUsageRecord::new(
                tenant_owner,
                "transcribe",
                usage_dimensions::AUDIO_SECONDS,
                4.0,
                UsageQuality::Estimated,
            )
            .key(key("usage-2"))
            .app_user_id(alice)
            .recording(recording_id)
            .model(Some("model-a".into()), Some("1.0.0".into()))
            .machine(&machine)
            .occurred_at("2026-03-01T00:11:00Z"),
        )
        .await
        .unwrap();
    test.store
        .append_usage_record(
            &NewUsageRecord::new(
                tenant_owner,
                "transcribe",
                usage_dimensions::AUDIO_SECONDS,
                6.0,
                UsageQuality::Measured,
            )
            .key(key("usage-3"))
            .app_user_id(alice)
            .recording(recording_id)
            .model(Some("model-a".into()), Some("1.0.0".into()))
            .occurred_at("2026-03-02T01:00:00Z"),
        )
        .await
        .unwrap();
    test.store
        .append_usage_record(
            &NewUsageRecord::new(
                tenant_owner,
                "transcribe",
                usage_dimensions::AUDIO_SECONDS,
                3.0,
                UsageQuality::Measured,
            )
            .key(key("usage-4"))
            .app_user_id(alice)
            .model(Some("model-a".into()), Some("1.0.0".into()))
            .occurred_at("2026-04-01T05:00:00Z"),
        )
        .await
        .unwrap();
    test.store
        .append_usage_record(
            &NewUsageRecord::new(
                tenant_owner,
                "transcribe",
                usage_dimensions::AUDIO_SECONDS,
                8.0,
                UsageQuality::Measured,
            )
            .key(key("usage-bob"))
            .app_user_id(bob)
            .model(Some("model-b".into()), Some("1.0.0".into()))
            .machine(&machine)
            .occurred_at("2026-03-01T00:15:00Z"),
        )
        .await
        .unwrap();
    test.store
        .append_usage_record(
            &NewUsageRecord::new(
                other_owner,
                "transcribe",
                usage_dimensions::AUDIO_SECONDS,
                15.0,
                UsageQuality::Measured,
            )
            .key(key("usage-other"))
            .app_user_id(other_user)
            .model(Some("model-a".into()), Some("1.0.0".into()))
            .machine(&machine_unpriced)
            .occurred_at("2026-03-01T00:20:00Z"),
        )
        .await
        .unwrap();
    test.store
        .append_usage_record(
            &NewUsageRecord::new(
                tenant_owner,
                "upload_audio",
                usage_dimensions::BYTES,
                100.0,
                UsageQuality::Measured,
            )
            .key(key("usage-job"))
            .app_user_id(alice)
            .resource("job", Uuid::new_v4())
            .occurred_at("2026-03-01T00:25:00Z"),
        )
        .await
        .unwrap();

    // Compute dimensions and one unpriced machine.
    for (name, dimension, amount, occurred) in [
        (
            "gpu",
            usage_dimensions::GPU_SECONDS,
            1800.0,
            "2026-03-01T00:10:00Z",
        ),
        (
            "cpu",
            usage_dimensions::CPU_SECONDS,
            3600.0,
            "2026-03-01T00:11:00Z",
        ),
        (
            "ram",
            usage_dimensions::RAM_GB_SECONDS,
            3600.0,
            "2026-03-01T00:12:00Z",
        ),
        (
            "machine",
            usage_dimensions::MACHINE_SECONDS,
            1800.0,
            "2026-03-01T00:12:00Z",
        ),
    ] {
        test.store
            .append_usage_record(
                &NewUsageRecord::new(
                    tenant_owner,
                    "transcribe",
                    dimension,
                    amount,
                    UsageQuality::Measured,
                )
                .key(key(&format!("compute-{name}")))
                .app_user_id(alice)
                .recording(recording_id)
                .model(Some("model-a".into()), Some("1.0.0".into()))
                .machine(&machine)
                .occurred_at(occurred),
            )
            .await
            .unwrap();
    }
    test.store
        .append_usage_record(
            &NewUsageRecord::new(
                other_owner,
                "transcribe",
                usage_dimensions::GPU_SECONDS,
                100.0,
                UsageQuality::Measured,
            )
            .key(key("compute-unpriced"))
            .app_user_id(other_user)
            .model(Some("model-a".into()), Some("1.0.0".into()))
            .machine(&machine_unpriced)
            .occurred_at("2026-03-01T00:20:00Z"),
        )
        .await
        .unwrap();

    // Every overhead cause plus shared overhead. Only failed_attempt is on the
    // machine hour being reconciled below.
    let overhead_cases = [
        (
            "failed",
            OverheadCause::FailedAttempt,
            "transcribe",
            usage_dimensions::GPU_SECONDS,
            900.0,
            Some(machine.as_str()),
            "2026-03-01T00:13:00Z",
        ),
        (
            "shadow",
            OverheadCause::ShadowModel,
            "shadow_evaluate",
            usage_dimensions::GPU_SECONDS,
            300.0,
            None,
            "2026-03-01T03:00:00Z",
        ),
        (
            "reembed",
            OverheadCause::Reembedding,
            "reembed",
            usage_dimensions::AUDIO_SECONDS,
            5.0,
            None,
            "2026-03-01T03:01:00Z",
        ),
        (
            "eval",
            OverheadCause::Evaluation,
            "evaluate",
            usage_dimensions::GPU_SECONDS,
            100.0,
            None,
            "2026-03-01T03:02:00Z",
        ),
        (
            "email",
            OverheadCause::Email,
            "email",
            usage_dimensions::ITEMS,
            10.0,
            None,
            "2026-03-01T03:03:00Z",
        ),
    ];
    for (name, cause, operation, dimension, amount, record_machine, occurred) in overhead_cases {
        let mut record = NewUsageRecord::new(
            tenant_owner,
            operation,
            dimension,
            amount,
            UsageQuality::Estimated,
        )
        .key(key(&format!("overhead-{name}")))
        .app_user_id(alice)
        .occurred_at(occurred)
        .overhead(cause);
        if let Some(record_machine) = record_machine {
            record = record.machine(record_machine);
        }
        test.store.append_usage_record(&record).await.unwrap();
    }
    test.store
        .append_usage_record(
            &NewUsageRecord::shared_overhead(
                "shared_service",
                usage_dimensions::ITEMS,
                1.0,
                UsageQuality::Measured,
            )
            .key(key("shared"))
            .occurred_at("2026-03-01T03:04:00Z"),
        )
        .await
        .unwrap();

    let mut book = PriceBook::with_documented_aws();
    book.aws.region = Some("us-east-1".into());
    book.email.usd_per_message = Some(dec("0.01"));
    book.operation_prices.insert(
        "reembed".into(),
        std::collections::BTreeMap::from([("audio_seconds".into(), dec("0.0001"))]),
    );
    book.operation_prices.insert(
        "shared_service".into(),
        std::collections::BTreeMap::from([("items".into(), dec("0.0001"))]),
    );
    let engine = PricingEngine::new(book);
    test.store
        .generate_costs(&engine, None, None)
        .await
        .unwrap();
    let reconciled = test
        .store
        .reconcile_machine_hour_cost(&engine, &machine, "2026-03-01T00:00:00Z")
        .await
        .unwrap();
    assert!(
        reconciled.reconciliation.idle_cost_usd > dec("0"),
        "{reconciled:?}"
    );

    // Every admin report endpoint accepts read_only, billing, full and legacy,
    // and rejects narrower scopes.
    let paths = [
        "/v1/admin/usage",
        "/v1/admin/costs",
        "/v1/admin/costs/machines",
        "/v1/admin/costs/overhead",
        "/v1/admin/performance",
    ];
    for path in paths {
        for (scope, key, allowed) in [
            ("read_only", &read_key, true),
            ("billing", &billing_key, true),
            ("tenants", &tenants_key, false),
            ("settings", &settings_key, false),
            ("full", &full_key, true),
            ("legacy", &legacy, true),
        ] {
            let response = test.get(path, key).await;
            let status = response.status().as_u16();
            if allowed {
                assert_eq!(status, 200, "GET {path} with {scope}");
            } else {
                assert_eq!(status, 403, "GET {path} with {scope}");
            }
        }
    }

    // Usage filters, steps, grouping, pagination, indicators and privacy.
    let base = format!(
        "/v1/admin/usage?tenant_id={}&from=2026-03-01T00:00:00Z&to=2026-04-02T00:00:00Z",
        tenant.0
    );
    let total_usage = test.json(&base, &read_key).await;
    assert_eq!(total_usage["indicators"]["estimated"], true);
    assert!(total_usage["rows"].as_array().unwrap().len() >= 2);
    let audio_total: f64 = total_usage["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["dimension"] == "audio_seconds" && row["billable"] == true)
        .map(|row| row["amount"].as_f64().unwrap())
        .sum();
    assert!(
        (audio_total - 31.0).abs() < 1e-9,
        "audio total {audio_total}"
    );

    for (filter_name, value) in [
        ("app_id", app.0.to_string()),
        ("user_id", alice.to_string()),
        ("recording_id", recording_id.to_string()),
        ("model", "model-a".into()),
        ("machine", machine.clone()),
        ("resource_type", "job".into()),
    ] {
        let url = format!(
            "/v1/admin/usage?tenant_id={}&from=2026-03-01T00:00:00Z&to=2026-04-02T00:00:00Z&{filter_name}={value}",
            tenant.0
        );
        let body = test.json(&url, &read_key).await;
        let rows = body["rows"].as_array().unwrap();
        assert!(!rows.is_empty(), "filter {filter_name} returned no rows");
    }
    let job_rows = test
        .json(
            &format!("/v1/admin/usage?tenant_id={}&resource_type=job", tenant.0),
            &read_key,
        )
        .await;
    assert_eq!(job_rows["rows"][0]["dimension"], "bytes");

    for (group, step, expect) in [
        ("tenant", "day", "tenant_id"),
        ("app", "day", "app_id"),
        ("user", "day", "user_id"),
        ("recording", "day", "recording_id"),
        ("tenant,model", "month", "model"),
        ("machine,resource_type", "hour", "machine"),
    ] {
        let body = test
            .json(
                &format!(
                    "/v1/admin/usage?tenant_id={}&from=2026-03-01T00:00:00Z&to=2026-04-02T00:00:00Z&group_by={group}&step={step}",
                    tenant.0
                ),
                &read_key,
            )
            .await;
        assert!(
            !body["rows"].as_array().unwrap().is_empty(),
            "group {group}"
        );
        assert!(body["rows"][0].get(expect).is_some(), "missing {expect}");
        assert_eq!(body["step"], step);
    }
    let month_rows = test
        .json(
            &format!(
                "/v1/admin/usage?tenant_id={}&group_by=user&step=month",
                tenant.0
            ),
            &read_key,
        )
        .await;
    assert_eq!(
        month_rows["rows"].as_array().unwrap()[0]["bucket_start"],
        "2026-03-01T00:00:00Z"
    );
    assert!(
        month_rows["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["bucket_start"] == "2026-04-01T00:00:00Z")
    );

    let page1 = test
        .json(
            &format!(
                "/v1/admin/usage?tenant_id={}&group_by=user&step=day&limit=1",
                tenant.0
            ),
            &read_key,
        )
        .await;
    let cursor = page1["next_cursor"].as_str().unwrap();
    let page2 = test
        .json(
            &format!(
                "/v1/admin/usage?tenant_id={}&group_by=user&step=day&limit=1&cursor={cursor}",
                tenant.0
            ),
            &read_key,
        )
        .await;
    assert_ne!(page1["rows"][0], page2["rows"][0]);
    let page2_repeat = test
        .json(
            &format!(
                "/v1/admin/usage?tenant_id={}&group_by=user&step=day&limit=1&cursor={cursor}",
                tenant.0
            ),
            &read_key,
        )
        .await;
    assert_eq!(page2, page2_repeat, "cursor page must be stable");

    let usage_csv = test
        .get(
            &format!(
                "/v1/admin/usage?tenant_id={}&group_by=user&format=csv",
                tenant.0
            ),
            &read_key,
        )
        .await;
    assert_eq!(usage_csv.status(), 200);
    assert!(
        usage_csv
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("text/csv")
    );
    let usage_csv_text = usage_csv.text().await.unwrap();
    assert!(usage_csv_text.starts_with("bucket_start,"));
    assert!(usage_csv_text.contains(&alice.to_string()));

    // Cost reconciliation, raw/markup/tenant price split, idle/overhead and
    // unpriced/estimated/settling indicators.
    let costs = test
        .json(
            "/v1/admin/costs?from=2026-03-01T00:00:00Z&to=2026-04-02T00:00:00Z&group_by=tenant&step=month",
            &read_key,
        )
        .await;
    let raw = dec(costs["totals"]["raw_cost_usd"].as_str().unwrap());
    let markup = dec(costs["totals"]["markup_usd"].as_str().unwrap());
    let tenant_price = dec(costs["totals"]["tenant_price_usd"].as_str().unwrap());
    let attributed_raw = dec(costs["totals"]["attributed_raw_cost_usd"].as_str().unwrap());
    let overhead_raw = dec(costs["totals"]["overhead_raw_cost_usd"].as_str().unwrap());
    let idle_raw = dec(costs["totals"]["idle_raw_cost_usd"].as_str().unwrap());
    assert_eq!(raw, attributed_raw + overhead_raw + idle_raw);
    assert!(markup > dec("0"));
    assert_eq!(tenant_price, attributed_raw + markup);
    assert!(overhead_raw > dec("0"));
    assert!(idle_raw > dec("0"));
    assert_eq!(costs["indicators"]["estimated"], true);
    assert_eq!(costs["indicators"]["unpriced"], true);
    assert_eq!(costs["indicators"]["settling"], true);
    let row_raw: rust_decimal::Decimal = costs["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| dec(row["raw_cost_usd"].as_str().unwrap()))
        .sum();
    assert_eq!(row_raw, raw, "grouped rows sum to grand total");

    // Filtering by an unpriced tenant still reports unpriced costs and no PII.
    let other_costs = test
        .json(
            &format!(
                "/v1/admin/costs?tenant_id={}&from=2026-03-01T00:00:00Z&to=2026-03-02T00:00:00Z&group_by=tenant",
                other_tenant.0
            ),
            &read_key,
        )
        .await;
    assert_eq!(other_costs["indicators"]["unpriced"], true);
    assert_eq!(
        other_costs["rows"][0]["tenant_id"],
        other_tenant.0.to_string()
    );

    let costs_csv = test
        .get(
            &format!(
                "/v1/admin/costs?tenant_id={}&group_by=tenant&format=csv",
                tenant.0
            ),
            &read_key,
        )
        .await;
    let costs_csv_text = costs_csv.text().await.unwrap();
    assert!(costs_csv_text.starts_with("bucket_start,"));
    assert!(costs_csv_text.contains("raw_cost_usd"));
    assert!(costs_csv_text.contains(&tenant.0.to_string()));

    let cost_page1 = test
        .json(
            &format!(
                "/v1/admin/costs?tenant_id={}&group_by=category&step=day&limit=1",
                tenant.0
            ),
            &read_key,
        )
        .await;
    let cost_cursor = cost_page1["next_cursor"].as_str().unwrap();
    let cost_page2 = test
        .json(
            &format!(
                "/v1/admin/costs?tenant_id={}&group_by=category&step=day&limit=1&cursor={cost_cursor}",
                tenant.0
            ),
            &read_key,
        )
        .await;
    assert_ne!(cost_page1["rows"][0], cost_page2["rows"][0]);

    // Machine report: use, idle time, costs and unpriced indicator.
    let machines = test
        .json(
            &format!(
                "/v1/admin/costs/machines?from=2026-03-01T00:00:00Z&to=2026-03-02T00:00:00Z&machine={machine}"
            ),
            &read_key,
        )
        .await;
    let machine_row = &machines["rows"][0];
    assert_eq!(machine_row["machine"], machine);
    assert!(machine_row["attributed_seconds"].as_f64().unwrap() > 0.0);
    assert!(machine_row["idle_seconds"].as_f64().unwrap() > 0.0);
    assert!(machine_row["idle_raw_cost_usd"].as_str().unwrap() != "0");
    assert!(dec(machine_row["raw_cost_usd"].as_str().unwrap()) > dec("0"));
    let unpriced_machine = test
        .json(
            &format!(
                "/v1/admin/costs/machines?from=2026-03-01T00:00:00Z&to=2026-03-02T00:00:00Z&machine={machine_unpriced}"
            ),
            &read_key,
        )
        .await;
    assert_eq!(unpriced_machine["rows"][0]["unpriced"], true);

    // Overhead report: all causes, tenant involvement and idle separately.
    let overhead = test
        .json(
            &format!(
                "/v1/admin/costs/overhead?from=2026-03-01T00:00:00Z&to=2026-03-02T00:00:00Z&tenant_id={}",
                tenant.0
            ),
            &read_key,
        )
        .await;
    let causes: Vec<&str> = overhead["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["cause"].as_str().unwrap())
        .collect();
    for cause in [
        "failed_attempt",
        "shadow_model",
        "reembedding",
        "evaluation",
        "email",
    ] {
        assert!(
            causes.contains(&cause),
            "missing overhead cause {cause}: {causes:?}"
        );
    }
    let overhead_all = test
        .json(
            "/v1/admin/costs/overhead?from=2026-03-01T00:00:00Z&to=2026-03-02T00:00:00Z",
            &read_key,
        )
        .await;
    let all_causes: Vec<&str> = overhead_all["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["cause"].as_str().unwrap())
        .collect();
    for cause in [
        "failed_attempt",
        "shadow_model",
        "reembedding",
        "evaluation",
        "email",
        "shared_service",
        "idle",
    ] {
        assert!(
            all_causes.contains(&cause),
            "missing overhead cause {cause}: {all_causes:?}"
        );
    }
    let overhead_total = dec(overhead_all["totals"]["raw_cost_usd"].as_str().unwrap());
    let overhead_only = dec(overhead_all["totals"]["overhead_raw_cost_usd"]
        .as_str()
        .unwrap());
    let idle_only = dec(overhead_all["totals"]["idle_raw_cost_usd"]
        .as_str()
        .unwrap());
    assert_eq!(overhead_total, overhead_only + idle_only);
    let idle_row = overhead_all["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["cause"] == "idle")
        .unwrap();
    assert!(idle_row["tenant_id"].is_null());
    let failed_row = overhead_all["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["cause"] == "failed_attempt" && row["tenant_id"] == tenant.0.to_string())
        .unwrap();
    assert_eq!(failed_row["tenant_id"], tenant.0.to_string());

    let overhead_csv = test
        .get(
            "/v1/admin/costs/overhead?format=csv&from=2026-03-01T00:00:00Z&to=2026-03-02T00:00:00Z",
            &read_key,
        )
        .await;
    let overhead_csv_text = overhead_csv.text().await.unwrap();
    assert!(overhead_csv_text.starts_with("cause,tenant_id,"));

    let machines_csv = test
        .get(
            "/v1/admin/costs/machines?format=csv&from=2026-03-01T00:00:00Z&to=2026-03-02T00:00:00Z",
            &read_key,
        )
        .await;
    let machines_csv_text = machines_csv.text().await.unwrap();
    assert!(machines_csv_text.starts_with("machine,"));

    // No response or CSV export contains tenant-entered text or user references.
    let serialized = format!(
        "{total_usage} {job_rows} {month_rows} {page1} {page2} {usage_csv_text} {costs} {other_costs} {costs_csv_text} {machines} {unpriced_machine} {overhead} {overhead_all} {overhead_csv_text} {machines_csv_text}"
    );
    for secret in [
        "Secret App Name",
        "secret-tenant-",
        secret_user_ref.as_str(),
        "patient-secret-bob@example.com",
        secret_title.as_str(),
        "secret-host",
    ] {
        assert!(!serialized.contains(secret), "reporting leaked {secret}");
    }

    test.cleanup().await;
}

#[tokio::test]
async fn admin_performance_combines_replicas_and_percentiles() {
    let test = setup(424291).await;
    let legacy = test.admin_key().await;
    let (_id, key) = test.create_credential(&legacy, &["read_only"]).await;
    let suffix = Uuid::new_v4().simple().to_string();
    let route = format!("/v1/perf-{suffix}");
    let machine = format!("perf-machine-{}", Uuid::new_v4().simple());
    record_heartbeat(&test.store, &machine, "2026-05-01T12:00:00Z", 3600.0).await;

    let fixed_minute = chrono::DateTime::parse_from_rfc3339("2026-05-01T12:00:00Z")
        .unwrap()
        .timestamp()
        / 60;
    let labels = [
        ("http.request.method", "GET"),
        ("http.route", route.as_str()),
        ("http.response.status_code", "200"),
    ];
    let mut all_rows = Vec::new();
    for (replica, values) in [
        ("replica-a", vec![0.02_f64, 0.03_f64]),
        ("replica-b", vec![0.4_f64]),
    ] {
        let telemetry = Telemetry::new(TelemetryConfig {
            service_name: "sap-server".into(),
            service_role: "api".into(),
            instance_id: replica.into(),
            environment: "test".into(),
            ..TelemetryConfig::new("sap-server", "api")
        });
        for value in values {
            telemetry.record_histogram(spec::HTTP_SERVER_REQUEST_DURATION, &labels, value);
        }
        if replica == "replica-a" {
            telemetry.record_counter(
                spec::SAP_JOBS_COMPLETED,
                &[("queue", "default"), ("work_kind", "transcribe")],
                3,
            );
            telemetry.record_counter(
                spec::SAP_API_ERRORS,
                &[
                    ("http.request.method", "POST"),
                    ("http.route", "/v1/jobs"),
                    ("http.response.status_code", "500"),
                ],
                2,
            );
        } else {
            telemetry.record_histogram(
                spec::SAP_JOBS_QUEUE_AGE,
                &[("queue", "default"), ("work_kind", "transcribe")],
                2.0,
            );
        }
        for mut row in telemetry.take_minute_summaries() {
            row.minute = fixed_minute;
            all_rows.push(row);
        }
    }
    test.store
        .upsert_performance_summaries(&all_rows)
        .await
        .unwrap();
    // A second replica's queue sample in the same minute must combine too.
    let mut queue_rows = Vec::new();
    let telemetry = Telemetry::new(TelemetryConfig {
        service_name: "sap-server".into(),
        service_role: "api".into(),
        instance_id: "replica-a".into(),
        environment: "test".into(),
        ..TelemetryConfig::new("sap-server", "api")
    });
    telemetry.record_histogram(
        spec::SAP_JOBS_QUEUE_AGE,
        &[("queue", "default"), ("work_kind", "transcribe")],
        4.0,
    );
    for mut row in telemetry.take_minute_summaries() {
        row.minute = fixed_minute;
        queue_rows.push(row);
    }
    test.store
        .upsert_performance_summaries(&queue_rows)
        .await
        .unwrap();
    let report = test
        .json(
            "/v1/admin/performance?from=2026-05-01T11:59:00Z&to=2026-05-01T12:01:00Z",
            &key,
        )
        .await;
    let latency = report["latency"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["route"] == route)
        .expect("combined latency row");
    assert_eq!(latency["count"], 3);
    let average = latency["average_seconds"].as_f64().unwrap();
    assert!((average - 0.15).abs() < 1e-6, "average {average}");
    let p50 = latency["p50_seconds"].as_f64().unwrap();
    let p95 = latency["p95_seconds"].as_f64().unwrap();
    assert!(p50 > 0.0 && p50 <= 0.06, "combined p50 {p50}");
    assert!(p95 > 0.3 && p95 <= 0.5, "combined p95 {p95}");
    let max = latency["max_seconds"].as_f64().unwrap();
    assert!((max - 0.4).abs() < 1e-6, "max {max}");

    let throughput = report["throughput"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["metric"] == spec::SAP_JOBS_COMPLETED)
        .expect("jobs completed row");
    assert_eq!(throughput["total"].as_f64().unwrap(), 3.0);
    let errors = report["errors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["metric"] == spec::SAP_API_ERRORS)
        .expect("api errors row");
    assert_eq!(errors["count"].as_f64().unwrap(), 2.0);
    assert_eq!(errors["status_code"], "500");
    let queue_delay = report["queue_delay"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["metric"] == spec::SAP_JOBS_QUEUE_AGE)
        .expect("queue delay row");
    assert_eq!(queue_delay["count"], 2);
    let capacity = &report["capacity"];
    assert!(
        capacity["machines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["machine_id"] == machine && row["cpu_count"] == 4)
    );
    assert!(capacity["queues"].is_array());
    assert!(capacity["active_workers"].is_number());

    let step_report = test
        .json(
            "/v1/admin/performance?from=2026-05-01T11:59:00Z&to=2026-05-01T12:01:00Z&step=hour",
            &key,
        )
        .await;
    let step_latency = step_report["latency"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["route"] == route)
        .unwrap();
    assert_eq!(step_latency["bucket_start"], "2026-05-01T12:00:00Z");

    test.cleanup().await;
}

#[tokio::test]
async fn admin_reporting_year_scale_queries_use_rollups_and_stay_fast() {
    let test = setup(424292).await;
    let legacy = test.admin_key().await;
    let tenant = TenantId::new();
    let app = AppId::new();
    sqlx::query("INSERT INTO tenants (id, name, state) VALUES ($1, $2, 'active')")
        .bind(tenant.0)
        .bind(format!("year-{}", tenant.0))
        .execute(test.store.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO apps (id, tenant_id, name) VALUES ($1, $2, $3)")
        .bind(app.0)
        .bind(tenant.0)
        .bind(format!("year-app-{}", tenant.0))
        .execute(test.store.pool())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO usage_rollups \
         (granularity, bucket_start, tenant_id, app_id, operation, dimension, quality, \
          billable, resource_kind, model, machine, amount, record_count) \
         SELECT 'hour', gs, $1, $2, 'transcribe', 'audio_seconds', 'measured', true, \
                'recording', 'model-year', 'machine-year', 1.0, 1 \
         FROM generate_series('2025-01-01T00:00:00Z'::timestamptz, \
                              '2025-12-31T23:00:00Z'::timestamptz, interval '1 hour') gs",
    )
    .bind(tenant.0)
    .bind(app.0)
    .execute(test.store.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO usage_rollups \
         (granularity, bucket_start, tenant_id, app_id, operation, dimension, quality, \
          billable, resource_kind, model, machine, amount, record_count) \
         SELECT 'day', gs, $1, $2, 'transcribe', 'audio_seconds', 'measured', true, \
                'recording', 'model-year', 'machine-year', 24.0, 24 \
         FROM generate_series('2025-01-01T00:00:00Z'::timestamptz, \
                              '2025-12-31T00:00:00Z'::timestamptz, interval '1 day') gs",
    )
    .bind(tenant.0)
    .bind(app.0)
    .execute(test.store.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO cost_rollups \
         (granularity, bucket_start, tenant_id, app_id, operation, dimension, category, \
          billing_class, model, machine, raw_cost_usd, markup_usd, tenant_price_usd, \
          record_count, unpriced_count, estimated_count, provisional_count) \
         SELECT 'hour', gs, $1, $2, 'transcribe', 'gpu_seconds', 'gpu', 'attributed', \
                'model-year', 'machine-year', 0.1, 0.01, 0.11, 1, 0, 0, 0 \
         FROM generate_series('2025-01-01T00:00:00Z'::timestamptz, \
                              '2025-12-31T23:00:00Z'::timestamptz, interval '1 hour') gs",
    )
    .bind(tenant.0)
    .bind(app.0)
    .execute(test.store.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO cost_rollups \
         (granularity, bucket_start, tenant_id, app_id, operation, dimension, category, \
          billing_class, model, machine, raw_cost_usd, markup_usd, tenant_price_usd, \
          record_count, unpriced_count, estimated_count, provisional_count) \
         SELECT 'day', gs, $1, $2, 'transcribe', 'gpu_seconds', 'gpu', 'attributed', \
                'model-year', 'machine-year', 2.4, 0.24, 2.64, 24, 0, 0, 0 \
         FROM generate_series('2025-01-01T00:00:00Z'::timestamptz, \
                              '2025-12-31T00:00:00Z'::timestamptz, interval '1 day') gs",
    )
    .bind(tenant.0)
    .bind(app.0)
    .execute(test.store.pool())
    .await
    .unwrap();

    let index_names: Vec<String> = sqlx::query_scalar(
        "SELECT indexname FROM pg_indexes \
         WHERE tablename IN ('usage_rollups', 'cost_rollups')",
    )
    .fetch_all(test.store.pool())
    .await
    .unwrap();
    for expected in [
        "usage_rollups_bucket",
        "usage_rollups_machine",
        "usage_rollups_model",
        "cost_rollups_bucket",
        "cost_rollups_tenant",
        "cost_rollups_machine",
    ] {
        assert!(
            index_names.iter().any(|name| name == expected),
            "missing index {expected}"
        );
    }
    let usage_plan: Vec<String> = sqlx::query_scalar(
        "EXPLAIN SELECT SUM(amount) FROM usage_rollups \
         WHERE granularity = 'hour' AND tenant_id = $1 \
           AND bucket_start >= '2025-01-01T00:00:00Z'::timestamptz \
           AND bucket_start < '2026-01-01T00:00:00Z'::timestamptz",
    )
    .bind(tenant.0)
    .fetch_all(test.store.pool())
    .await
    .unwrap();
    let usage_plan = usage_plan.join("\n");
    assert!(usage_plan.contains("usage_rollups"), "{usage_plan}");
    assert!(!usage_plan.contains("usage_records"), "{usage_plan}");

    let start = Instant::now();
    let usage = test
        .json(
            &format!(
                "/v1/admin/usage?tenant_id={}&from=2025-01-01T00:00:00Z&to=2026-01-01T00:00:00Z&group_by=tenant&step=month",
                tenant.0
            ),
            &legacy,
        )
        .await;
    let costs = test
        .json(
            &format!(
                "/v1/admin/costs?tenant_id={}&from=2025-01-01T00:00:00Z&to=2026-01-01T00:00:00Z&group_by=tenant&step=month",
                tenant.0
            ),
            &legacy,
        )
        .await;
    let elapsed = start.elapsed();
    assert!(elapsed.as_secs_f64() < 5.0, "year queries took {elapsed:?}");
    assert_eq!(usage["rows"].as_array().unwrap().len(), 12);
    let usage_sum: f64 = usage["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["amount"].as_f64().unwrap())
        .sum();
    assert!((usage_sum - 8760.0).abs() < 1e-6, "usage sum {usage_sum}");
    assert_eq!(costs["rows"].as_array().unwrap().len(), 12);
    let raw = dec(costs["totals"]["raw_cost_usd"].as_str().unwrap());
    assert_eq!(raw, dec("876.0"));

    test.cleanup().await;
}
