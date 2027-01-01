use std::collections::HashMap;
use std::sync::Arc;

use rust_decimal::Decimal;
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::cost::{
    ExternalServicePrice, PriceBook, PricingEngine, StoragePrice, parse_decimal,
};
use sap_domain::{
    ApiKeyId, AppId, DraftMode, NetworkClass, NetworkDirection, OverheadCause, RecordingId,
    RecordingSource, ResourceKind, ResourceOwner, TenantId, UsageQuality, usage_dimensions,
};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, all_scopes, generate_api_key, hash_credential};
use sap_server::settings::{SettingsRuntime, base_document_from_state};
use sap_store::{NewUsageRecord, Store};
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

impl TestServer {
    async fn stop(self) {
        self.server.abort();
        let _ = tokio::fs::remove_dir_all(self.root).await;
    }
}

async fn state_with_dollars(
    store: &Store,
    root: &std::path::Path,
    dollars: Option<bool>,
) -> api::AppState {
    let local = Arc::new(LocalAudioStore::new(root));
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
        email: None,
        scheduling: Default::default(),
    };
    let mut base = base_document_from_state(&state).await;
    if let Some(dollars) = dollars {
        base["reporting.dollars_enabled"] = json!(dollars);
    }
    state.settings = SettingsRuntime::new(
        &format!("reporting-test-{}", Uuid::new_v4().simple()),
        "api",
        base,
        Vec::new(),
        None,
    );
    state
}

async fn serve_state(
    store: &Store,
    root: &std::path::Path,
    dollars: Option<bool>,
) -> (String, tokio::task::JoinHandle<()>) {
    let state = state_with_dollars(store, root, dollars).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server =
        tokio::spawn(async move { axum::serve(listener, api::router(state)).await.unwrap() });
    (format!("http://{address}"), server)
}

async fn setup(lock_id: i64, dollars: Option<bool>) -> TestServer {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(lock_id)
        .execute(&mut *db_lock)
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("sap-reporting-test-{}", Uuid::new_v4()));
    let (base, server) = serve_state(&store, &root, dollars).await;
    TestServer {
        store,
        client: reqwest::Client::new(),
        base,
        root,
        server,
        _lock: db_lock,
    }
}

async fn app_key(store: &Store, app_id: AppId, scopes: &[&str]) -> String {
    let principal = store.app_principal(app_id).await.unwrap().unwrap();
    let secret = generate_api_key("sapk_");
    let scopes: Vec<String> = scopes.iter().map(|scope| (*scope).to_owned()).collect();
    store
        .create_api_key(
            ApiKeyId::new(),
            principal,
            &hash_credential(&secret),
            "member",
            &scopes,
            None,
        )
        .await
        .unwrap();
    secret
}

async fn tenant_key(store: &Store, tenant_id: TenantId, scopes: &[&str]) -> String {
    let secret = generate_api_key("sapk_");
    let scopes: Vec<String> = scopes.iter().map(|scope| (*scope).to_owned()).collect();
    store
        .create_tenant_admin_key(
            tenant_id,
            ApiKeyId::new(),
            &hash_credential(&secret),
            &scopes,
            None,
        )
        .await
        .unwrap();
    secret
}

async fn create_owner(store: &Store, tenant: TenantId, label: &str) -> (AppId, ResourceOwner) {
    let app = AppId::new();
    store
        .create_app(
            app,
            tenant,
            &format!("{label}-app-{}", Uuid::new_v4().simple()),
        )
        .await
        .unwrap();
    (
        app,
        ResourceOwner {
            tenant_id: tenant,
            app_id: app,
        },
    )
}

async fn create_recording(store: &Store, owner: ResourceOwner, title: &str) -> RecordingId {
    let session = store
        .create_session(owner, "local", DraftMode::Server, "audio/webm", json!({}))
        .await
        .unwrap();
    store
        .create_recording(
            owner,
            session,
            RecordingSource::Upload,
            Some(title),
            None,
            None,
        )
        .await
        .unwrap()
}

fn dec(value: &str) -> Decimal {
    parse_decimal(value).unwrap()
}

fn price_book(storage_destination: &str) -> PriceBook {
    let mut book = PriceBook::default();
    book.storage.insert(
        storage_destination.into(),
        StoragePrice {
            usd_per_gb_month: Some(dec("0.02")),
            ..StoragePrice::default()
        },
    );
    book.network.usd_per_gb_internet_out = Some(dec("0.09"));
    book.email.usd_per_message = Some(dec("0.01"));
    book.external_services.insert(
        "llm".into(),
        ExternalServicePrice {
            usd_per_unit: Some(dec("0.001")),
            usd_per_token: Some(dec("0.000002")),
        },
    );
    book
}

fn assert_no_forbidden_cost_fields(value: &Value) {
    let text = value.to_string();
    for forbidden in [
        "raw_cost",
        "markup",
        "idle",
        "machine",
        "price_snapshot",
        "unit_price",
        "price_source",
        "secret-machine",
        "secret-title",
    ] {
        assert!(
            !text.contains(forbidden),
            "response leaked forbidden field {forbidden}: {text}"
        );
    }
}

#[tokio::test]
async fn tenant_reporting_scopes_filters_markup_cursors_csv_finality_and_adjustments() {
    let test = setup(424270, None).await;
    let suffix = Uuid::new_v4().simple().to_string();

    let tenant1 = TenantId::new();
    let tenant2 = TenantId::new();
    test.store
        .create_tenant(tenant1, &format!("reporting-a-{suffix}"))
        .await
        .unwrap();
    test.store
        .create_tenant(tenant2, &format!("reporting-b-{suffix}"))
        .await
        .unwrap();
    let (app_a, owner_a) = create_owner(&test.store, tenant1, "a").await;
    let (app_b, owner_b) = create_owner(&test.store, tenant1, "b").await;
    let (app_c, owner_c) = create_owner(&test.store, tenant2, "c").await;
    let actor = test
        .store
        .create_global_principal("sysadmin")
        .await
        .unwrap();

    test.store
        .set_tenant_markup(
            actor,
            tenant1,
            dec("10"),
            Some("2026-01-01T00:00:00Z"),
            "tenant one markup",
        )
        .await
        .unwrap();
    test.store
        .set_tenant_markup(
            actor,
            tenant2,
            dec("50"),
            Some("2026-01-01T00:00:00Z"),
            "tenant two markup",
        )
        .await
        .unwrap();

    let rec_a = create_recording(&test.store, owner_a, "secret-title-a").await;
    let rec_b = create_recording(&test.store, owner_b, "secret-title-b").await;
    let rec_c = create_recording(&test.store, owner_c, "secret-title-c").await;
    let rec_prov = create_recording(&test.store, owner_a, "secret-title-prov").await;

    let user_a = test.store.resolve_app_user(owner_a, "alice").await.unwrap();
    let user_b = test.store.resolve_app_user(owner_b, "alice").await.unwrap();
    let user_c = test.store.resolve_app_user(owner_c, "alice").await.unwrap();
    assert_ne!(user_a, user_b);
    assert_ne!(user_a, user_c);

    let gb_hours = 730.0_f64 * f64::from(1024_u32 * 1024 * 1024);
    let storage_destination = format!("local-{suffix}");
    let secret_machine = format!("secret-machine-{suffix}");
    let usage_a_storage = test
        .store
        .append_usage_record(
            &NewUsageRecord::new(
                owner_a,
                "storage_audio",
                usage_dimensions::BYTE_HOURS,
                gb_hours,
                UsageQuality::Measured,
            )
            .key("report:a:storage")
            .app_user_id(user_a)
            .recording(rec_a.0)
            .destination(&storage_destination)
            .machine(&secret_machine)
            .occurred_at("2026-03-01T00:10:00Z"),
        )
        .await
        .unwrap()
        .unwrap();
    test.store
        .append_usage_record(
            &NewUsageRecord::new(
                owner_a,
                "network_transfer",
                usage_dimensions::NETWORK_BYTES,
                f64::from(1024_u32 * 1024 * 1024),
                UsageQuality::Measured,
            )
            .key("report:a:network")
            .app_user_id(user_a)
            .recording(rec_a.0)
            .network_class(NetworkClass::Internet)
            .direction(NetworkDirection::Out)
            .machine(&secret_machine)
            .occurred_at("2026-03-01T01:10:00Z"),
        )
        .await
        .unwrap();
    test.store
        .append_usage_record(
            &NewUsageRecord::new(
                owner_a,
                "transcribe",
                usage_dimensions::GPU_SECONDS,
                60.0,
                UsageQuality::Estimated,
            )
            .key("report:a:overhead")
            .app_user_id(user_a)
            .recording(rec_a.0)
            .overhead(OverheadCause::FailedAttempt)
            .occurred_at("2026-03-01T01:20:00Z"),
        )
        .await
        .unwrap();
    test.store
        .append_usage_record(
            &NewUsageRecord::new(
                owner_a,
                "email",
                usage_dimensions::ITEMS,
                10.0,
                UsageQuality::Measured,
            )
            .key("report:a:email")
            .recording(rec_a.0)
            .overhead(OverheadCause::Email)
            .occurred_at("2026-03-01T01:30:00Z"),
        )
        .await
        .unwrap();
    test.store
        .append_usage_record(
            &NewUsageRecord::new(
                owner_a,
                "storage_audio",
                usage_dimensions::BYTE_HOURS,
                gb_hours,
                UsageQuality::Measured,
            )
            .key("report:a:unpriced")
            .app_user_id(user_a)
            .recording(rec_prov.0)
            .destination("unconfigured")
            .occurred_at("2026-03-01T00:30:00Z"),
        )
        .await
        .unwrap();
    test.store
        .append_usage_record(
            &NewUsageRecord::new(
                owner_b,
                "storage_audio",
                usage_dimensions::BYTE_HOURS,
                gb_hours,
                UsageQuality::Measured,
            )
            .key("report:b:storage")
            .app_user_id(user_b)
            .recording(rec_b.0)
            .destination(&storage_destination)
            .occurred_at("2026-03-02T00:10:00Z"),
        )
        .await
        .unwrap();
    test.store
        .append_usage_record(
            &NewUsageRecord::new(
                owner_c,
                "storage_audio",
                usage_dimensions::BYTE_HOURS,
                gb_hours,
                UsageQuality::Measured,
            )
            .key("report:c:storage")
            .app_user_id(user_c)
            .recording(rec_c.0)
            .destination(&storage_destination)
            .occurred_at("2026-03-01T00:10:00Z"),
        )
        .await
        .unwrap();

    let engine = PricingEngine::new(price_book(&storage_destination));
    let generated = test
        .store
        .generate_costs(
            &engine,
            Some("2026-01-01T00:00:00Z"),
            Some("2027-01-01T00:00:00Z"),
        )
        .await
        .unwrap();
    assert!(generated.cost_records >= 6);

    let app_a_key = app_key(&test.store, app_a, &["metrics:read"]).await;
    let app_a_no_metrics = app_key(&test.store, app_a, &["jobs:read"]).await;
    let app_b_key = app_key(&test.store, app_b, &["metrics:read"]).await;
    let app_c_key = app_key(&test.store, app_c, &["metrics:read"]).await;
    let tenant1_key = tenant_key(&test.store, tenant1, &["usage:read"]).await;
    let tenant1_no_usage = tenant_key(&test.store, tenant1, &[]).await;
    let tenant2_key = tenant_key(&test.store, tenant2, &["usage:read"]).await;

    // Missing credentials, missing scope, tenant admin scope, and inactive grant denial.
    let response = test
        .client
        .get(format!("{}/v1/usage", test.base))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 401);
    for path in ["/v1/usage", "/v1/costs"] {
        let response = test
            .client
            .get(format!("{}{path}", test.base))
            .bearer_auth(&app_a_no_metrics)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403, "{path} without metrics:read");
        let response = test
            .client
            .get(format!("{}{path}", test.base))
            .bearer_auth(&tenant1_no_usage)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403, "{path} tenant without usage:read");
    }
    for path in [
        format!("/v1/recordings/{}/cost", rec_a.0),
        format!("/v1/recordings/{}/cost", rec_b.0),
        "/v1/usage".to_owned(),
        "/v1/costs".to_owned(),
    ] {
        let response = test
            .client
            .get(format!("{}{path}", test.base))
            .bearer_auth(&tenant1_no_usage)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403, "{path}");
    }

    // Short-lived user grants cannot read usage or costs even with all scopes.
    let grant_token = format!("sapg_{}", Uuid::new_v4().simple());
    let grant_scopes: Vec<String> = all_scopes().into_iter().collect();
    assert!(
        test.store
            .create_resource_grant(
                Uuid::new_v4(),
                owner_a,
                ResourceKind::Recording,
                rec_a.0,
                "alice",
                "member",
                &grant_scopes,
                &hash_credential(&grant_token),
                3600,
            )
            .await
            .unwrap()
    );
    for path in [
        "/v1/usage".to_owned(),
        "/v1/costs".to_owned(),
        format!("/v1/recordings/{}/cost", rec_a.0),
    ] {
        let response = test
            .client
            .get(format!("{}{path}", test.base))
            .bearer_auth(&grant_token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403, "grant must be denied on {path}");
    }

    // App A sees only its own app's usage; same app-scoped reference in app B is distinct.
    let usage: Value = test
        .client
        .get(format!(
            "{}/v1/usage?group_by=resource_type&from=2026-03-01T00:00:00Z&to=2026-03-03T00:00:00Z",
            test.base
        ))
        .bearer_auth(&app_a_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(usage["dollars_enabled"], true);
    let rows = usage["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{usage}");
    let byte_hours = rows
        .iter()
        .find(|row| row["resource_type"] == "byte_hours")
        .unwrap();
    let quantity = byte_hours["quantity"].as_f64().unwrap();
    assert!((quantity - 2.0 * gb_hours).abs() < 1e-3, "{usage}");
    assert_eq!(byte_hours["adjustments_count"], 0);
    assert_eq!(byte_hours["estimated"], false);
    assert!(
        rows.iter()
            .any(|row| row["resource_type"] == "network_bytes"
                && (row["quantity"].as_f64().unwrap() - 1_073_741_824.0).abs() < 1e-3)
    );
    let text = usage.to_string();
    assert!(!text.contains(&rec_b.0.to_string()));
    assert!(!text.contains(&rec_c.0.to_string()));

    let by_user: Value = test
        .client
        .get(format!(
            "{}/v1/usage?group_by=user&user_reference=alice&from=2026-03-01T00:00:00Z&to=2026-03-03T00:00:00Z",
            test.base
        ))
        .bearer_auth(&app_a_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let user_rows = by_user["rows"].as_array().unwrap();
    assert_eq!(user_rows.len(), 1);
    assert_eq!(user_rows[0]["user_id"], user_a.to_string());
    assert_eq!(user_rows[0]["user_reference"], "alice");
    assert_ne!(user_rows[0]["user_id"], user_b.to_string());

    let app_b_user: Value = test
        .client
        .get(format!(
            "{}/v1/usage?group_by=user&user_reference=alice&from=2026-03-01T00:00:00Z&to=2026-03-03T00:00:00Z",
            test.base
        ))
        .bearer_auth(&app_b_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(app_b_user["rows"][0]["user_id"], user_b.to_string());
    assert_eq!(app_b_user["rows"][0]["user_reference"], "alice");

    // App A cannot use filters to reach app B, and foreign recording costs are 404.
    let foreign_filter = test
        .client
        .get(format!("{}/v1/usage?app_id={}", test.base, app_b.0))
        .bearer_auth(&app_a_key)
        .send()
        .await
        .unwrap();
    assert_eq!(foreign_filter.status(), 403);
    let foreign_recording: Value = test
        .client
        .get(format!(
            "{}/v1/usage?recording_id={}&from=2026-03-01T00:00:00Z&to=2026-03-04T00:00:00Z",
            test.base, rec_b.0
        ))
        .bearer_auth(&app_a_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(foreign_recording["rows"].as_array().unwrap().len(), 0);
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings/{}/cost", test.base, rec_b.0))
            .bearer_auth(&app_a_key)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings/{}/cost", test.base, rec_a.0))
            .bearer_auth(&app_c_key)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    // Tenant admin sees both apps in its tenant and never tenant two.
    let tenant_usage: Value = test
        .client
        .get(format!(
            "{}/v1/usage?group_by=app,user,resource_type&from=2026-03-01T00:00:00Z&to=2026-03-04T00:00:00Z",
            test.base
        ))
        .bearer_auth(&tenant1_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let tenant_rows = tenant_usage["rows"].as_array().unwrap();
    assert_eq!(tenant_rows.len(), 3, "{tenant_usage}");
    assert!(
        tenant_rows
            .iter()
            .any(|row| row["app_id"] == app_a.0.to_string()
                && row["resource_type"] == "byte_hours"
                && row["user_id"] == user_a.to_string()
                && row["user_reference"] == "alice")
    );
    assert!(
        tenant_rows
            .iter()
            .any(|row| row["app_id"] == app_b.0.to_string()
                && row["user_id"] == user_b.to_string()
                && row["user_reference"] == "alice")
    );
    assert!(!tenant_usage.to_string().contains(&rec_c.0.to_string()));
    assert!(!tenant_usage.to_string().contains(&user_c.to_string()));

    let filtered_tenant: Value = test
        .client
        .get(format!(
            "{}/v1/usage?app_id={}&group_by=app",
            test.base, app_b.0
        ))
        .bearer_auth(&tenant1_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(filtered_tenant["rows"].as_array().unwrap().len(), 1);
    assert_eq!(filtered_tenant["rows"][0]["app_id"], app_b.0.to_string());
    let cross_tenant_filter: Value = test
        .client
        .get(format!("{}/v1/usage?app_id={}", test.base, app_c.0))
        .bearer_auth(&tenant1_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cross_tenant_filter["rows"].as_array().unwrap().len(), 0);
    let tenant2_usage: Value = test
        .client
        .get(format!(
            "{}/v1/usage?group_by=app&from=2026-03-01T00:00:00Z&to=2026-03-04T00:00:00Z",
            test.base
        ))
        .bearer_auth(&tenant2_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tenant2_usage["rows"].as_array().unwrap().len(), 1);
    assert_eq!(tenant2_usage["rows"][0]["app_id"], app_c.0.to_string());

    // Costs include tenant markup and exclude raw cost, markup, admin-only overhead, email, idle and machine names.
    let costs: Value = test
        .client
        .get(format!(
            "{}/v1/costs?group_by=resource_type&from=2026-03-01T00:00:00Z&to=2026-03-03T00:00:00Z",
            test.base
        ))
        .bearer_auth(&app_a_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_no_forbidden_cost_fields(&costs);
    let cost_rows = costs["rows"].as_array().unwrap();
    let object_storage = cost_rows
        .iter()
        .find(|row| row["resource_type"] == "object_storage")
        .unwrap();
    assert_eq!(
        dec(object_storage["amount_usd"].as_str().unwrap()),
        dec("0.022")
    );
    let network = cost_rows
        .iter()
        .find(|row| row["resource_type"] == "network")
        .unwrap();
    assert_eq!(dec(network["amount_usd"].as_str().unwrap()), dec("0.099"));
    assert!(
        !cost_rows.iter().any(|row| row["resource_type"] == "email"),
        "admin-only email cost must not be returned: {costs}"
    );
    assert!(
        !costs.to_string().contains("external_service") && !costs.to_string().contains("overhead"),
        "admin-only overhead must not be returned: {costs}"
    );

    let tenant_costs: Value = test
        .client
        .get(format!(
            "{}/v1/costs?group_by=app,resource_type&from=2026-03-01T00:00:00Z&to=2026-03-04T00:00:00Z",
            test.base
        ))
        .bearer_auth(&tenant1_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_no_forbidden_cost_fields(&tenant_costs);
    assert_eq!(tenant_costs["rows"].as_array().unwrap().len(), 3);
    assert!(!tenant_costs.to_string().contains(&app_c.0.to_string()));
    let costs_c: Value = test
        .client
        .get(format!(
            "{}/v1/costs?group_by=app&from=2026-03-01T00:00:00Z&to=2026-03-04T00:00:00Z",
            test.base
        ))
        .bearer_auth(&app_c_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        dec(costs_c["rows"][0]["amount_usd"].as_str().unwrap()),
        dec("0.03")
    );

    // Time steps and recording grouping.
    let hourly: Value = test
        .client
        .get(format!(
            "{}/v1/costs?group_by=time&step=hour&from=2026-03-01T00:00:00Z&to=2026-03-04T00:00:00Z",
            test.base
        ))
        .bearer_auth(&app_a_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hourly["rows"].as_array().unwrap().len(), 2, "{hourly}");
    let monthly_for_tenant: Value = test
        .client
        .get(format!(
            "{}/v1/usage?group_by=time&step=month&from=2026-03-01T00:00:00Z&to=2026-04-01T00:00:00Z",
            test.base
        ))
        .bearer_auth(&tenant1_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        monthly_for_tenant["rows"][0]["bucket_start"],
        "2026-03-01T00:00:00Z"
    );
    let by_recording: Value = test
        .client
        .get(format!(
            "{}/v1/costs?group_by=recording&from=2026-03-01T00:00:00Z&to=2026-03-04T00:00:00Z",
            test.base
        ))
        .bearer_auth(&app_a_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(by_recording["rows"].as_array().unwrap().len(), 2);
    assert!(by_recording["rows"].as_array().unwrap().iter().any(|row| {
        row["recording_id"] == rec_a.0.to_string()
            && dec(row["amount_usd"].as_str().unwrap()) == dec("0.121")
    }));

    // Recording cost finality: measured/priced is final; unpriced is provisional.
    let rec_cost: Value = test
        .client
        .get(format!("{}/v1/recordings/{}/cost", test.base, rec_a.0))
        .bearer_auth(&app_a_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_no_forbidden_cost_fields(&rec_cost);
    assert_eq!(rec_cost["status"], "final");
    assert_eq!(dec(rec_cost["amount_usd"].as_str().unwrap()), dec("0.121"));
    assert_eq!(rec_cost["adjustments"].as_array().unwrap().len(), 0);
    let prov_cost: Value = test
        .client
        .get(format!("{}/v1/recordings/{}/cost", test.base, rec_prov.0))
        .bearer_auth(&app_a_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prov_cost["status"], "provisional");
    assert_eq!(prov_cost["unpriced"], true);
    assert_eq!(
        dec(prov_cost["amount_usd"].as_str().unwrap()),
        Decimal::ZERO
    );
    let tenant_rec_b: Value = test
        .client
        .get(format!("{}/v1/recordings/{}/cost", test.base, rec_b.0))
        .bearer_auth(&tenant1_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tenant_rec_b["status"], "final");
    assert_eq!(
        test.client
            .get(format!("{}/v1/recordings/{}/cost", test.base, rec_c.0))
            .bearer_auth(&tenant1_key)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    // Late price recalculation appends a visible adjustment findable by recorded time.
    let recorded_before_adjustment = (chrono::Utc::now() - chrono::Duration::seconds(2))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    test.store
        .set_cost_price_override(
            actor,
            "storage",
            &storage_destination,
            "usd_per_gb_month",
            dec("0.03"),
            Some("2026-03-01T00:00:00Z"),
            "late storage rate correction",
        )
        .await
        .unwrap();
    let recalc = test
        .store
        .recalculate_costs(
            &engine,
            actor,
            "late storage correction",
            Some("2026-03-01T00:00:00Z"),
            Some("2026-03-03T00:00:00Z"),
            Some(tenant1),
        )
        .await
        .unwrap();
    assert!(recalc.adjustments_written >= 1);

    let adjusted_rec: Value = test
        .client
        .get(format!("{}/v1/recordings/{}/cost", test.base, rec_a.0))
        .bearer_auth(&app_a_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_no_forbidden_cost_fields(&adjusted_rec);
    assert_eq!(adjusted_rec["status"], "adjusted", "{adjusted_rec}");
    assert_eq!(
        dec(adjusted_rec["original_amount_usd"].as_str().unwrap()),
        dec("0.121")
    );
    assert_eq!(
        dec(adjusted_rec["adjustment_amount_usd"].as_str().unwrap()),
        dec("0.011")
    );
    assert_eq!(
        dec(adjusted_rec["amount_usd"].as_str().unwrap()),
        dec("0.132")
    );
    let adjustments = adjusted_rec["adjustments"].as_array().unwrap();
    assert_eq!(adjustments.len(), 1);
    assert_eq!(adjustments[0]["reason"], "late storage correction");
    assert_eq!(
        dec(adjustments[0]["amount_usd"].as_str().unwrap()),
        dec("0.011")
    );
    assert_eq!(adjustments[0]["resource_type"], "object_storage");
    assert!(
        adjustments[0]["recorded_at"].as_str().unwrap() > recorded_before_adjustment.as_str(),
        "{adjusted_rec}"
    );

    let late_costs: Value = test
        .client
        .get(format!(
            "{}/v1/costs?adjustments_only=true&recorded_from={}&group_by=recording",
            test.base, recorded_before_adjustment
        ))
        .bearer_auth(&app_a_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let late_rows = late_costs["rows"].as_array().unwrap();
    assert_eq!(late_rows.len(), 1, "{late_costs}");
    assert_eq!(late_rows[0]["recording_id"], rec_a.0.to_string());
    assert_eq!(
        dec(late_rows[0]["amount_usd"].as_str().unwrap()),
        dec("0.011")
    );
    assert_eq!(
        dec(late_rows[0]["adjustments_usd"].as_str().unwrap()),
        dec("0.011")
    );
    assert_eq!(late_rows[0]["adjustments_count"], 1);
    let earlier_costs: Value = test
        .client
        .get(format!(
            "{}/v1/costs?adjustments_only=true&recorded_to={}&group_by=recording",
            test.base, recorded_before_adjustment
        ))
        .bearer_auth(&app_a_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(earlier_costs["rows"].as_array().unwrap().len(), 0);

    // Usage corrections are signed, visible net, and separately findable by recorded time.
    let recorded_before_usage_correction = (chrono::Utc::now() - chrono::Duration::seconds(2))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    test.store
        .append_usage_record(
            &NewUsageRecord::new(
                owner_a,
                "storage_audio",
                usage_dimensions::BYTE_HOURS,
                -gb_hours,
                UsageQuality::Measured,
            )
            .key("report:a:storage:correction")
            .app_user_id(user_a)
            .recording(rec_a.0)
            .destination(&storage_destination)
            .occurred_at("2026-03-01T00:15:00Z")
            .correction(Some(usage_a_storage), "late usage correction"),
        )
        .await
        .unwrap();
    let corrected_usage: Value = test
        .client
        .get(format!(
            "{}/v1/usage?group_by=recording,resource_type&from=2026-03-01T00:00:00Z&to=2026-03-03T00:00:00Z",
            test.base
        ))
        .bearer_auth(&app_a_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let rec_a_usage = corrected_usage["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| {
            row["recording_id"] == rec_a.0.to_string() && row["resource_type"] == "byte_hours"
        })
        .unwrap();
    assert!(rec_a_usage["quantity"].as_f64().unwrap().abs() < 1e-3);
    assert!((rec_a_usage["adjustment_quantity"].as_f64().unwrap() + gb_hours).abs() < 1e-3);
    assert_eq!(rec_a_usage["adjustments_count"], 1);
    let late_usage: Value = test
        .client
        .get(format!(
            "{}/v1/usage?adjustments_only=true&recorded_from={}&group_by=recording",
            test.base, recorded_before_usage_correction
        ))
        .bearer_auth(&app_a_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(late_usage["rows"].as_array().unwrap().len(), 1);
    assert!((late_usage["rows"][0]["quantity"].as_f64().unwrap() + gb_hours).abs() < 1e-3);
    assert_eq!(late_usage["rows"][0]["adjustments_count"], 1);

    // Stable keyset cursors paginate without duplicates and reject changed queries/scopes.
    let first_page: Value = test
        .client
        .get(format!(
            "{}/v1/costs?group_by=resource_type&from=2026-03-01T00:00:00Z&to=2026-03-03T00:00:00Z&limit=1",
            test.base
        ))
        .bearer_auth(&app_a_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let cursor = first_page["next_cursor"].as_str().unwrap();
    assert_eq!(first_page["rows"].as_array().unwrap().len(), 1);
    let second_page: Value = test
        .client
        .get(format!(
            "{}/v1/costs?group_by=resource_type&from=2026-03-01T00:00:00Z&to=2026-03-03T00:00:00Z&limit=1&cursor={}",
            test.base, cursor
        ))
        .bearer_auth(&app_a_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(second_page["rows"].as_array().unwrap().len(), 1);
    assert_ne!(
        first_page["rows"][0]["resource_type"],
        second_page["rows"][0]["resource_type"]
    );
    assert!(second_page["next_cursor"].is_null());
    let changed_query = test
        .client
        .get(format!(
            "{}/v1/costs?group_by=resource_type&from=2026-03-01T00:00:00Z&to=2026-03-04T00:00:00Z&limit=1&cursor={}",
            test.base, cursor
        ))
        .bearer_auth(&app_a_key)
        .send()
        .await
        .unwrap();
    assert_eq!(changed_query.status(), 400);
    let cross_scope_cursor = test
        .client
        .get(format!(
            "{}/v1/costs?group_by=resource_type&from=2026-03-01T00:00:00Z&to=2026-03-03T00:00:00Z&limit=1&cursor={}",
            test.base, cursor
        ))
        .bearer_auth(&app_b_key)
        .send()
        .await
        .unwrap();
    assert_eq!(cross_scope_cursor.status(), 400);
    let bad_cursor = test
        .client
        .get(format!("{}/v1/usage?cursor=not-a-cursor", test.base))
        .bearer_auth(&app_a_key)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_cursor.status(), 400);

    // CSV exports use stable headers and honour cursor headers.
    let csv_response = test
        .client
        .get(format!(
            "{}/v1/costs?format=csv&group_by=resource_type&from=2026-03-01T00:00:00Z&to=2026-03-03T00:00:00Z&limit=1",
            test.base
        ))
        .bearer_auth(&app_a_key)
        .send()
        .await
        .unwrap();
    assert_eq!(csv_response.status(), 200);
    assert!(
        csv_response
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("text/csv")
    );
    assert!(csv_response.headers().get("x-sap-next-cursor").is_some());
    let csv = csv_response.text().await.unwrap();
    assert!(csv.starts_with("bucket_start,app_id,user_id,user_reference,recording_id,resource_type,quantity,amount_usd,adjustments_usd,adjustments_count,provisional,unpriced,latest_recorded_at\n"), "{csv}");
    assert_eq!(csv.lines().count(), 2);
    assert!(!csv.contains("raw_cost") && !csv.contains("markup") && !csv.contains("machine"));
    assert_no_forbidden_cost_fields(&Value::String(csv.clone()));
    let usage_csv = test
        .client
        .get(format!(
            "{}/v1/usage?format=csv&group_by=resource_type&from=2026-03-01T00:00:00Z&to=2026-03-03T00:00:00Z",
            test.base
        ))
        .bearer_auth(&app_a_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(usage_csv.starts_with(
        "bucket_start,app_id,user_id,user_reference,recording_id,resource_type,quantity,adjustment_quantity,adjustments_count,estimated,latest_recorded_at\n"
    ));

    // Invalid filters and parameters fail clearly.
    for query in [
        "step=week",
        "group_by=tenant",
        "resource_type=nonsense",
        "from=not-a-time",
        "limit=0",
        "limit=1001",
        "format=xml",
        "from=2026-03-02T00:00:00Z&to=2026-03-01T00:00:00Z",
    ] {
        let response = test
            .client
            .get(format!("{}/v1/usage?{query}", test.base))
            .bearer_auth(&app_a_key)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400, "query {query} should be rejected");
    }
    let bad_recording = test
        .client
        .get(format!("{}/v1/recordings/not-a-uuid/cost", test.base))
        .bearer_auth(&app_a_key)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_recording.status(), 400);

    // Deployment dollars-off mode disables dollar endpoints and leaves usage available.
    let (dollars_off_base, dollars_off_server) =
        serve_state(&test.store, &test.root, Some(false)).await;
    for path in [
        "/v1/costs".to_owned(),
        format!("/v1/recordings/{}/cost", rec_a.0),
    ] {
        let response = test
            .client
            .get(format!("{dollars_off_base}{path}"))
            .bearer_auth(&app_a_key)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403, "{path}");
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["error"], "dollar_amounts_disabled", "{body}");
    }
    let usage_only: Value = test
        .client
        .get(format!(
            "{dollars_off_base}/v1/usage?group_by=recording&from=2026-03-01T00:00:00Z&to=2026-03-03T00:00:00Z",
        ))
        .bearer_auth(&app_a_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(usage_only["dollars_enabled"], false);
    assert!(!usage_only["rows"].as_array().unwrap().is_empty());
    assert!(!usage_only.to_string().contains("amount_usd"));
    dollars_off_server.abort();

    test.stop().await;
}
