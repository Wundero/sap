use rust_decimal::Decimal;
use sap_domain::cost::{
    AwsCostConfig, AwsRateOrigin, CostBillingClass, CostCategory, PriceBook, PricingEngine,
    documented_aws_rates, parse_decimal, validate_estimator_registry,
};
use sap_domain::{AppId, OverheadCause, ResourceOwner, TenantId, UsageQuality, usage_dimensions};
use sap_server::costs::{
    AwsCredentials, AwsPricingClient, parse_price_list_response, resolve_aws_rate,
};
use sap_store::{MachineHeartbeatRecord, NewUsageRecord, Store};
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn db_url() -> String {
    std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into())
}

async fn owner(store: &Store, label: &str) -> (TenantId, AppId, ResourceOwner) {
    let suffix = Uuid::new_v4().simple().to_string();
    let tenant = TenantId::new();
    store
        .create_tenant(tenant, &format!("costs-{label}-{suffix}"))
        .await
        .unwrap();
    let app = AppId::new();
    store
        .create_app(app, tenant, &format!("costs-{label}-app-{suffix}"))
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

fn dec(value: &str) -> Decimal {
    parse_decimal(value).unwrap()
}

fn cost_book() -> PriceBook {
    let mut book = PriceBook::with_documented_aws();
    book.aws.region = Some("us-east-1".into());
    book.storage.insert(
        "local".into(),
        sap_domain::cost::StoragePrice {
            usd_per_gb_month: Some(dec("0.02")),
            ..sap_domain::cost::StoragePrice::default()
        },
    );
    book.network.usd_per_gb_internet_out = Some(dec("0.09"));
    book.email.usd_per_message = Some(dec("0.01"));
    book.external_services.insert(
        "llm".into(),
        sap_domain::cost::ExternalServicePrice {
            usd_per_unit: Some(dec("0.001")),
            usd_per_token: Some(dec("0.000002")),
        },
    );
    book
}

async fn record_heartbeat(store: &Store, machine: &str, at: &str, uptime: f64) {
    store
        .record_machine_heartbeat(&MachineHeartbeatRecord {
            machine_id: machine.into(),
            service_name: "sap-server".into(),
            service_role: "worker".into(),
            hostname: "gpu-host".into(),
            instance_type: "g4dn.xlarge".into(),
            hardware: json!({
                "cpu_model": "test cpu",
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
async fn costs_cover_precedence_markup_history_recalculation_and_idle_reconciliation() {
    let store = Store::connect(&db_url()).await.unwrap();
    let (tenant, _app, owner) = owner(&store, "engine").await;
    let actor = store.create_global_principal("sysadmin").await.unwrap();
    let machine = format!("gpu-{}", Uuid::new_v4().simple());
    record_heartbeat(&store, &machine, "2026-03-01T00:00:00Z", 100.0).await;
    record_heartbeat(&store, &machine, "2026-03-01T00:59:00Z", 3700.0).await;

    let markup_ten = store
        .set_tenant_markup(
            actor,
            tenant,
            dec("10"),
            Some("2026-02-01T00:00:00Z"),
            "standard markup",
        )
        .await
        .unwrap();
    assert_eq!(markup_ten.markup_percent, dec("10"));
    assert_eq!(
        store
            .tenant_markup_at(tenant, Some("2026-03-01T00:15:00Z"))
            .await
            .unwrap(),
        dec("10")
    );
    store
        .set_tenant_markup(
            actor,
            tenant,
            dec("20"),
            Some("2026-04-01T00:00:00Z"),
            "new quarter markup",
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .tenant_markup_at(tenant, Some("2026-03-15T00:00:00Z"))
            .await
            .unwrap(),
        dec("10")
    );
    assert_eq!(
        store
            .tenant_markup_at(tenant, Some("2026-04-02T00:00:00Z"))
            .await
            .unwrap(),
        dec("20")
    );
    assert_eq!(store.tenant_markup_history(tenant).await.unwrap().len(), 2);

    let hour = "2026-03-01T00:10:00Z";
    let gpu_usage = store
        .append_usage_record(
            &NewUsageRecord::new(
                owner,
                "transcribe",
                usage_dimensions::GPU_SECONDS,
                1800.0,
                UsageQuality::Measured,
            )
            .key("costs:gpu")
            .machine(&machine)
            .occurred_at(hour),
        )
        .await
        .unwrap()
        .unwrap();
    store
        .append_usage_record(
            &NewUsageRecord::new(
                owner,
                "transcribe",
                usage_dimensions::CPU_SECONDS,
                3600.0,
                UsageQuality::Measured,
            )
            .key("costs:cpu")
            .machine(&machine)
            .occurred_at("2026-03-01T00:11:00Z"),
        )
        .await
        .unwrap();
    store
        .append_usage_record(
            &NewUsageRecord::new(
                owner,
                "transcribe",
                usage_dimensions::RAM_GB_SECONDS,
                3600.0,
                UsageQuality::Measured,
            )
            .key("costs:ram")
            .machine(&machine)
            .occurred_at("2026-03-01T00:12:00Z"),
        )
        .await
        .unwrap();
    store
        .append_usage_record(
            &NewUsageRecord::new(
                owner,
                "transcribe",
                usage_dimensions::GPU_SECONDS,
                900.0,
                UsageQuality::Estimated,
            )
            .key("costs:failed")
            .machine(&machine)
            .occurred_at("2026-03-01T00:13:00Z")
            .overhead(OverheadCause::FailedAttempt),
        )
        .await
        .unwrap();
    store
        .append_usage_record(
            &NewUsageRecord::new(
                owner,
                "storage_audio",
                usage_dimensions::BYTE_HOURS,
                f64::from(730_u32) * f64::from(1024_u32 * 1024 * 1024),
                UsageQuality::Measured,
            )
            .key("costs:storage")
            .destination("local")
            .occurred_at("2026-03-01T00:20:00Z"),
        )
        .await
        .unwrap();
    store
        .append_usage_record(
            &NewUsageRecord::new(
                owner,
                "storage_audio",
                usage_dimensions::BYTE_HOURS,
                f64::from(730_u32) * f64::from(1024_u32 * 1024 * 1024),
                UsageQuality::Measured,
            )
            .key("costs:storage:unpriced")
            .destination("unconfigured")
            .occurred_at("2026-03-01T00:21:00Z"),
        )
        .await
        .unwrap();
    store
        .append_usage_record(
            &NewUsageRecord::new(
                owner,
                "email",
                usage_dimensions::ITEMS,
                10.0,
                UsageQuality::Measured,
            )
            .key("costs:email")
            .occurred_at("2026-03-01T00:22:00Z")
            .overhead(OverheadCause::Email),
        )
        .await
        .unwrap();
    store
        .append_usage_record(
            &NewUsageRecord::new(
                owner,
                "chat",
                usage_dimensions::EXTERNAL_UNITS,
                100.0,
                UsageQuality::Estimated,
            )
            .key("costs:external")
            .model(Some("llm".into()), None)
            .occurred_at("2026-03-01T00:23:00Z"),
        )
        .await
        .unwrap();
    store
        .append_usage_record(
            &NewUsageRecord::new(
                owner,
                "network_transfer",
                usage_dimensions::NETWORK_BYTES,
                f64::from(1024_u32 * 1024 * 1024),
                UsageQuality::Measured,
            )
            .key("costs:network")
            .network_class(sap_domain::NetworkClass::Internet)
            .direction(sap_domain::NetworkDirection::Out)
            .occurred_at("2026-03-01T00:24:00Z"),
        )
        .await
        .unwrap();

    let engine = PricingEngine::new(cost_book());
    let march = store
        .generate_costs(
            &engine,
            Some("2026-03-01T00:00:00Z"),
            Some("2026-04-01T00:00:00Z"),
        )
        .await
        .unwrap();
    assert!(march.cost_records >= 8);
    // Idempotent rerun inserts nothing.
    let rerun = store
        .generate_costs(
            &engine,
            Some("2026-03-01T00:00:00Z"),
            Some("2026-04-01T00:00:00Z"),
        )
        .await
        .unwrap();
    assert_eq!(rerun.cost_records, 0);

    let gpu_row = sqlx::query(
        "SELECT raw_cost_usd::text AS raw, markup_percent::text AS markup, \
                markup_usd::text AS markup_usd, tenant_price_usd::text AS tenant, \
                price_source, finality, usage_record_id \
         FROM cost_records WHERE usage_record_id = $1 AND entry_kind = 'cost'",
    )
    .bind(gpu_usage)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(dec(&gpu_row.get::<String, _>("raw")), dec("0.167"));
    assert_eq!(dec(&gpu_row.get::<String, _>("markup")), dec("10"));
    assert_eq!(dec(&gpu_row.get::<String, _>("markup_usd")), dec("0.0167"));
    assert_eq!(dec(&gpu_row.get::<String, _>("tenant")), dec("0.1837"));
    assert_eq!(gpu_row.get::<String, _>("price_source"), "aws_documented");
    assert_eq!(gpu_row.get::<String, _>("finality"), "final");

    let storage_cost: String = sqlx::query_scalar(
        "SELECT raw_cost_usd::text FROM cost_records \
         WHERE operation = 'storage_audio' AND dimension = 'byte_hours' \
           AND priced AND destination = 'local' AND tenant_id = $1 \
           AND category = 'object_storage' AND occurred_at < '2026-04-01'",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(dec(&storage_cost), dec("0.02"));

    let unpriced = sqlx::query(
        "SELECT priced, raw_cost_usd::text AS raw, price_source, finality, \
                unpriced_reason IS NOT NULL AS has_reason \
         FROM cost_records WHERE operation = 'storage_audio' AND NOT priced \
           AND tenant_id = $1",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(!unpriced.get::<bool, _>("priced"));
    assert_eq!(dec(&unpriced.get::<String, _>("raw")), Decimal::ZERO);
    assert_eq!(unpriced.get::<String, _>("price_source"), "unpriced");
    assert_eq!(unpriced.get::<String, _>("finality"), "provisional");
    assert!(unpriced.get::<bool, _>("has_reason"));

    let email = sqlx::query(
        "SELECT category, admin_only, raw_cost_usd::text AS raw, \
                tenant_price_usd::text AS tenant, overhead_cause \
         FROM cost_records WHERE operation = 'email' AND tenant_id = $1",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(email.get::<String, _>("category"), "email");
    assert!(email.get::<bool, _>("admin_only"));
    assert_eq!(dec(&email.get::<String, _>("raw")), dec("0.1"));
    assert_eq!(dec(&email.get::<String, _>("tenant")), Decimal::ZERO);
    assert_eq!(email.get::<String, _>("overhead_cause"), "email");

    let external = sqlx::query(
        "SELECT category, raw_cost_usd::text AS raw, priced FROM cost_records \
         WHERE operation = 'chat' AND dimension = 'external_units' AND tenant_id = $1",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(external.get::<String, _>("category"), "external_service");
    assert_eq!(dec(&external.get::<String, _>("raw")), dec("0.1"));
    assert!(external.get::<bool, _>("priced"));

    let network = sqlx::query_scalar::<_, String>(
        "SELECT raw_cost_usd::text FROM cost_records \
         WHERE operation = 'network_transfer' AND tenant_id = $1",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(dec(&network), dec("0.09"));

    // Later markup changes apply from their effective time and do not rewrite
    // the March snapshot.
    store
        .append_usage_record(
            &NewUsageRecord::new(
                owner,
                "storage_audio",
                usage_dimensions::BYTE_HOURS,
                f64::from(730_u32) * f64::from(1024_u32 * 1024 * 1024),
                UsageQuality::Measured,
            )
            .key("costs:storage:april")
            .destination("local")
            .occurred_at("2026-04-02T00:00:00Z"),
        )
        .await
        .unwrap();
    let april = store
        .generate_costs(
            &engine,
            Some("2026-04-01T00:00:00Z"),
            Some("2026-05-01T00:00:00Z"),
        )
        .await
        .unwrap();
    assert_eq!(april.cost_records, 1);
    let april_row = sqlx::query(
        "SELECT raw_cost_usd::text AS raw, markup_percent::text AS markup, \
                tenant_price_usd::text AS tenant \
         FROM cost_records WHERE idempotency_key LIKE 'usage:%' \
           AND occurred_at >= '2026-04-01' AND operation = 'storage_audio'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(dec(&april_row.get::<String, _>("raw")), dec("0.02"));
    assert_eq!(dec(&april_row.get::<String, _>("markup")), dec("20"));
    assert_eq!(dec(&april_row.get::<String, _>("tenant")), dec("0.024"));
    let march_snapshot: String = sqlx::query_scalar(
        "SELECT markup_percent::text FROM cost_records WHERE usage_record_id = $1",
    )
    .bind(gpu_usage)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(dec(&march_snapshot), dec("10"));

    // A later price change applies from its effective time and recalculation is
    // explicit, audited, and appends signed adjustments.
    store
        .set_cost_price_override(
            actor,
            "machine",
            &machine,
            "usd_per_gpu_hour",
            dec("0.5"),
            Some("2026-03-01T00:00:00Z"),
            "operator corrected GPU rate",
        )
        .await
        .unwrap();
    let recalc = store
        .recalculate_costs(
            &engine,
            actor,
            "apply corrected GPU price",
            Some("2026-03-01T00:00:00Z"),
            Some("2026-04-01T00:00:00Z"),
            Some(tenant),
        )
        .await
        .unwrap();
    assert!(recalc.records_processed >= 8);
    assert!(recalc.adjustments_written >= 2);
    let original_raw: String =
        sqlx::query_scalar("SELECT raw_cost_usd::text FROM cost_records WHERE usage_record_id = $1 AND entry_kind = 'cost'")
            .bind(gpu_usage)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(
        dec(&original_raw),
        dec("0.167"),
        "original row is immutable"
    );
    let new_gpu_total: String = sqlx::query_scalar(
        "SELECT SUM(raw_cost_usd)::text FROM cost_records \
         WHERE machine = $1 AND category = 'gpu' AND billing_class = 'attributed' \
           AND occurred_at < '2026-04-01'",
    )
    .bind(&machine)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(dec(&new_gpu_total), dec("0.25"));
    let new_overhead_total: String = sqlx::query_scalar(
        "SELECT SUM(raw_cost_usd)::text FROM cost_records \
         WHERE machine = $1 AND billing_class = 'overhead' AND overhead_cause = 'failed_attempt'",
    )
    .bind(&machine)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(dec(&new_overhead_total), dec("0.125"));

    let audit_actions: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM admin_audit WHERE actor_principal_id = $1 ORDER BY id",
    )
    .bind(actor.0)
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert!(audit_actions.contains(&"costs.markup.set".to_owned()));
    assert!(audit_actions.contains(&"costs.price.set".to_owned()));
    assert!(audit_actions.contains(&"costs.recalculate".to_owned()));
    let recalc_status: String =
        sqlx::query_scalar("SELECT status FROM cost_recalculations WHERE id = $1")
            .bind(recalc.id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(recalc_status, "completed");

    // Idle cost is admin-only and reconciles attributed + overhead + idle to
    // the full machine cost at the effective operator-overridden price.
    let effective_engine = PricingEngine::new(
        store
            .effective_price_book(&cost_book(), Some("2026-03-01T00:15:00Z"))
            .await
            .unwrap(),
    );
    let reconciled = store
        .reconcile_machine_hour_cost(&effective_engine, &machine, "2026-03-01T00:00:00Z")
        .await
        .unwrap();
    assert_eq!(
        reconciled.price_source,
        sap_domain::cost::PriceSource::OperatorOverride
    );
    assert!(reconciled.reconciliation.reconciles(), "{reconciled:?}");
    assert_eq!(
        reconciled.reconciliation.full_machine_cost_usd,
        dec("0.692")
    );
    assert_eq!(reconciled.reconciliation.attributed_cost_usd, dec("0.28"));
    assert_eq!(reconciled.reconciliation.overhead_cost_usd, dec("0.125"));
    assert_eq!(reconciled.reconciliation.idle_cost_usd, dec("0.287"));
    let idle_sum: String = sqlx::query_scalar(
        "SELECT SUM(raw_cost_usd)::text FROM cost_records \
         WHERE machine = $1 AND billing_class = 'idle'",
    )
    .bind(&machine)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(dec(&idle_sum), dec("0.287"));
    let idle_row = sqlx::query(
        "SELECT tenant_id, admin_only, tenant_price_usd::text AS tenant \
         FROM cost_records WHERE machine = $1 AND billing_class = 'idle' LIMIT 1",
    )
    .bind(&machine)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(idle_row.get::<Uuid, _>("tenant_id"), Uuid::nil());
    assert!(idle_row.get::<bool, _>("admin_only"));
    assert_eq!(dec(&idle_row.get::<String, _>("tenant")), Decimal::ZERO);

    // Explicit operator zero price is valid and not marked unpriced.
    store
        .set_cost_price_override(
            actor,
            "storage",
            "local",
            "usd_per_gb_month",
            Decimal::ZERO,
            Some("2026-05-01T00:00:00Z"),
            "zero-priced local disk",
        )
        .await
        .unwrap();
    let zero_engine = PricingEngine::new(
        store
            .effective_price_book(&cost_book(), Some("2026-05-02T00:00:00Z"))
            .await
            .unwrap(),
    );
    let zero = zero_engine
        .cost_usage(&sap_domain::cost::CostUsageInput {
            operation: "storage_audio".into(),
            dimension: "byte_hours".into(),
            amount: dec("730") * Decimal::from(sap_domain::cost::BYTES_PER_GB),
            destination: Some("local".into()),
            ..sap_domain::cost::CostUsageInput::default()
        })
        .unwrap();
    assert!(zero[0].line.priced);
    assert_eq!(zero[0].line.raw_cost_usd, Decimal::ZERO);
    assert_eq!(
        zero[0].line.price_source,
        sap_domain::cost::PriceSource::OperatorOverride
    );
    assert!(
        zero_engine
            .estimate_expected_cost(&sap_domain::cost::EstimateRequest {
                operation: "not_supported".into(),
                ..sap_domain::cost::EstimateRequest::default()
            })
            .is_err()
    );
    validate_estimator_registry().unwrap();
    let _ = (
        CostBillingClass::Attributed,
        CostCategory::Gpu,
        documented_aws_rates().len(),
    );
}

fn price_list_body(instance_type: &str, region: &str, hourly: &str) -> serde_json::Value {
    let product = json!({
        "product": {
            "attributes": {
                "instanceType": instance_type,
                "regionCode": region,
                "vcpu": "4",
                "memory": "16 GiB",
                "gpu": "1"
            }
        },
        "terms": {
            "OnDemand": {
                "TERM": {
                    "priceDimensions": {
                        "DIM": {
                            "unit": "Hrs",
                            "pricePerUnit": {"USD": hourly}
                        }
                    }
                }
            }
        }
    });
    json!({"PriceList": [product.to_string()]})
}

#[tokio::test]
async fn aws_price_lookup_caches_and_falls_back_during_outages() {
    let store = Store::connect(&db_url()).await.unwrap();
    let price_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(price_list_body(
            "g4dn.xlarge",
            "us-east-1",
            "0.700",
        )))
        .mount(&price_server)
        .await;
    let spot_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            "<DescribeSpotPriceHistoryResponse><spotPriceHistorySet><item>\
             <spotPrice>0.200</spotPrice></item></spotPriceHistorySet></DescribeSpotPriceHistoryResponse>",
        ))
        .mount(&spot_server)
        .await;
    let config = AwsCostConfig {
        price_list_endpoint: Some(format!("{}/", price_server.uri())),
        spot_endpoint: Some(format!("{}/", spot_server.uri())),
        ..AwsCostConfig::default()
    };
    let client = AwsPricingClient::with_credentials(
        config,
        AwsCredentials {
            access_key_id: "AKIDEXAMPLE".into(),
            secret_access_key: "secret".into(),
            session_token: None,
        },
    )
    .unwrap();
    let now = "2026-03-01T00:00:00Z";
    let live = resolve_aws_rate(&store, Some(&client), "g4dn.xlarge", "us-east-1", now, 3600)
        .await
        .unwrap();
    assert_eq!(live.origin, AwsRateOrigin::Live);
    assert_eq!(live.on_demand_hourly, dec("0.700"));
    assert_eq!(live.spot_hourly, Some(dec("0.200")));
    assert_eq!(live.vcpus, 4);
    assert_eq!(live.gpu_count, 1);

    let cached = store
        .cached_aws_rate(
            "g4dn.xlarge",
            "us-east-1",
            Some("2026-03-01T00:30:00Z"),
            false,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cached.origin, AwsRateOrigin::Cached);
    assert_eq!(cached.on_demand_hourly, dec("0.700"));

    let outage_server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500).set_body_string("outage"))
        .mount(&outage_server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500).set_body_string("outage"))
        .mount(&outage_server)
        .await;
    let outage_client = AwsPricingClient::with_credentials(
        AwsCostConfig {
            price_list_endpoint: Some(format!("{}/", outage_server.uri())),
            spot_endpoint: Some(format!("{}/", outage_server.uri())),
            ..AwsCostConfig::default()
        },
        AwsCredentials {
            access_key_id: "AKIDEXAMPLE".into(),
            secret_access_key: "secret".into(),
            session_token: None,
        },
    )
    .unwrap();
    // Fresh cache serves without touching the failing live endpoint.
    let fresh = resolve_aws_rate(
        &store,
        Some(&outage_client),
        "g4dn.xlarge",
        "us-east-1",
        "2026-03-01T00:30:00Z",
        3600,
    )
    .await
    .unwrap();
    assert_eq!(fresh.origin, AwsRateOrigin::Cached);
    assert_eq!(fresh.on_demand_hourly, dec("0.700"));

    // Make the cache stale; live outage falls back to the stale cached price.
    store
        .cache_aws_price(&live, "2026-02-01T00:00:00Z", &json!({"test": true}))
        .await
        .unwrap();
    let stale_fallback = resolve_aws_rate(
        &store,
        Some(&outage_client),
        "g4dn.xlarge",
        "us-east-1",
        now,
        3600,
    )
    .await
    .unwrap();
    assert_eq!(stale_fallback.origin, AwsRateOrigin::Cached);
    assert_eq!(stale_fallback.on_demand_hourly, dec("0.700"));

    // With no cache and a failing endpoint, resolution errors; the pricing
    // engine still uses the documented fixture rather than failing silently.
    store
        .delete_aws_price_cache("g4dn.xlarge", "us-east-1")
        .await
        .unwrap();
    let missing = resolve_aws_rate(
        &store,
        Some(&outage_client),
        "g4dn.xlarge",
        "us-east-1",
        now,
        3600,
    )
    .await;
    assert!(missing.is_err());
    let engine = PricingEngine::new(PriceBook::with_documented_aws());
    let quote = engine.machine_quote(&sap_domain::cost::MachineContext {
        machine_id: "aws-node".into(),
        provider: sap_domain::cost::MachineProvider::Aws,
        instance_type: "g4dn.xlarge".into(),
        region: Some("us-east-1".into()),
        vcpus: dec("4"),
        ram_gb: dec("16"),
        gpu_count: dec("1"),
        ..sap_domain::cost::MachineContext::default()
    });
    assert_eq!(quote.source, sap_domain::cost::PriceSource::AwsDocumented);
    assert_eq!(quote.whole_hourly_usd, dec("0.526"));

    // Parser also accepts the documented fixture body directly.
    let parsed = parse_price_list_response(
        &price_list_body("g4dn.xlarge", "us-east-1", "0.700"),
        "g4dn.xlarge",
        "us-east-1",
    )
    .unwrap();
    assert_eq!(parsed.hourly_usd, dec("0.700"));
}
