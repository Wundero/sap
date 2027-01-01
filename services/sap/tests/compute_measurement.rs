use std::time::{Duration, Instant};

use sap_domain::{AppId, ResourceOwner, TenantId, UsageQuality};
use sap_store::{MachineHeartbeatRecord, NewUsageRecord, Store};
use sap_telemetry::{
    BatchBasis, MeasurementAttribution, MeasurementEvent, MeasurementOutcome, MeasurementUnit,
    ModelUsageReport, UsageTracker,
};
use uuid::Uuid;

static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn db_url() -> String {
    std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into())
}

async fn owner(store: &Store, label: &str) -> ResourceOwner {
    let suffix = Uuid::new_v4().simple().to_string();
    let tenant = TenantId::new();
    store
        .create_tenant(tenant, &format!("compute-{label}-{suffix}"))
        .await
        .unwrap();
    let app = AppId::new();
    store
        .create_app(app, tenant, &format!("compute-{label}-app-{suffix}"))
        .await
        .unwrap();
    ResourceOwner {
        tenant_id: tenant,
        app_id: app,
    }
}

#[tokio::test]
async fn overlapping_tenants_divide_batch_usage_and_persist_idempotently() {
    let _guard = TEST_LOCK.lock().await;
    let store = Store::connect(&db_url()).await.unwrap();
    let mut lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424311)")
        .execute(&mut *lock)
        .await
        .unwrap();
    let first_owner = owner(&store, "first").await;
    let second_owner = owner(&store, "second").await;
    let machine = format!("machine-overlap-{}", Uuid::new_v4());
    let tracker = std::sync::Arc::new(UsageTracker::new(
        4.0,
        2.0,
        1,
        0.5,
        true,
        BatchBasis::AudioSeconds,
    ));
    let start = Instant::now();
    let first = tracker.begin_at(1.0, 1.0, start);
    let second = tracker.begin_at(1.0, 0.0, start);
    let end = start + Duration::from_secs(4);
    let first_report = tracker.finish_at(
        first,
        "transcribe",
        "shared-model",
        None,
        Some(1.0),
        None,
        MeasurementOutcome::Succeeded,
        None,
        end,
    );
    let second_report = tracker.finish_at(
        second,
        "transcribe",
        "shared-model",
        None,
        Some(1.0),
        None,
        MeasurementOutcome::Succeeded,
        None,
        end,
    );
    assert!((first_report.gpu_seconds + second_report.gpu_seconds - 2.0).abs() < 0.1);
    assert!(first_report.gpu_seconds <= 1.1);
    assert!(second_report.gpu_seconds <= 1.1);

    let mut records = Vec::new();
    for (report, resource_owner, job_id) in [
        (first_report, first_owner, Uuid::new_v4()),
        (second_report, second_owner, Uuid::new_v4()),
    ] {
        let mut event = MeasurementEvent::new(
            "transcribe",
            Some("shared-model".into()),
            1.0,
            MeasurementUnit::AudioSeconds,
            MeasurementOutcome::Succeeded,
            None,
        );
        event.report = Some(report);
        event.attribution = Some(MeasurementAttribution {
            tenant_id: Some(resource_owner.tenant_id.0),
            app_id: Some(resource_owner.app_id.0),
            job_id: Some(job_id),
            stage: Some("transcribe".into()),
            attempt: 1,
            machine: Some(machine.clone()),
            key_prefix: Some(format!("job:{job_id}")),
            ..MeasurementAttribution::default()
        });
        let mapped = sap_server::usage::ledger_records_for_event(&event);
        assert!(
            mapped.len() >= 4,
            "expected computer resource records: {mapped:?}"
        );
        assert!(
            mapped
                .iter()
                .all(|record| record.dimension != "audio_seconds")
        );
        records.extend(mapped);
    }
    store.append_usage_records(&records).await.unwrap();
    let inserted_again = store.append_usage_records(&records).await.unwrap();
    assert_eq!(inserted_again, 0, "duplicate idempotency keys are no-ops");
    let detail: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_records \
         WHERE machine = $1 AND dimension = 'gpu_seconds'",
    )
    .bind(&machine)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(
        (detail - 2.0).abs() < 0.2,
        "batch GPU time is divided, not doubled: {detail}"
    );
    let per_tenant: Vec<(Uuid, f64)> = sqlx::query_as(
        "SELECT tenant_id, SUM(amount)::float8 FROM usage_records \
         WHERE machine = $1 AND dimension = 'gpu_seconds' \
         GROUP BY tenant_id ORDER BY tenant_id",
    )
    .bind(&machine)
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(per_tenant.len(), 2);
    assert!(per_tenant.iter().all(|(_, amount)| *amount <= 1.1));
    store.rebuild_usage_rollups(None, None).await.unwrap();
    let rollup: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_rollups \
         WHERE dimension = 'gpu_seconds' AND granularity = 'hour' \
           AND tenant_id IN ($1, $2)",
    )
    .bind(first_owner.tenant_id.0)
    .bind(second_owner.tenant_id.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!((rollup - detail).abs() < 0.05);
}

#[tokio::test]
async fn machine_heartbeat_reconciles_attributed_plus_idle_to_uptime() {
    let _guard = TEST_LOCK.lock().await;
    let store = Store::connect(&db_url()).await.unwrap();
    let mut lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424312)")
        .execute(&mut *lock)
        .await
        .unwrap();
    let machine = format!("machine-{}", Uuid::new_v4());
    let first_owner = owner(&store, "reconcile-a").await;
    let second_owner = owner(&store, "reconcile-b").await;
    let hour = "2026-01-01T10:00:00Z";
    for (observed_at, uptime) in [
        ("2026-01-01T10:00:00Z", 100.0),
        ("2026-01-01T10:30:00Z", 1900.0),
        ("2026-01-01T10:59:00Z", 3700.0),
    ] {
        store
            .record_machine_heartbeat(&MachineHeartbeatRecord {
                machine_id: machine.clone(),
                service_name: "sap-server".into(),
                service_role: "worker".into(),
                hostname: "host-a".into(),
                instance_type: "g5.xlarge".into(),
                hardware: serde_json::json!({
                    "cpu_model": "test cpu",
                    "cpu_count": 8,
                    "memory_total_bytes": 16_000_000_000_u64,
                    "gpus": [{"index": 0, "name": "RTX 4090", "memory_total_mb": 23028.0}]
                }),
                uptime_seconds: uptime,
                gpu_device_share: 0.5,
                observed_at: Some(observed_at.into()),
            })
            .await
            .unwrap();
    }
    store
        .append_usage_record(
            &NewUsageRecord::new(
                first_owner,
                "transcribe",
                sap_domain::usage_dimensions::MACHINE_SECONDS,
                700.0,
                UsageQuality::Measured,
            )
            .key("reconcile:machine:a")
            .machine(&machine)
            .occurred_at("2026-01-01T10:15:00Z")
            .job(Uuid::new_v4()),
        )
        .await
        .unwrap();
    store
        .append_usage_record(
            &NewUsageRecord::new(
                second_owner,
                "transcribe",
                sap_domain::usage_dimensions::MACHINE_SECONDS,
                500.0,
                UsageQuality::Measured,
            )
            .key("reconcile:machine:b")
            .machine(&machine)
            .occurred_at("2026-01-01T10:45:00Z")
            .job(Uuid::new_v4()),
        )
        .await
        .unwrap();
    let reconciled = store.reconcile_machine_hour(&machine, hour).await.unwrap();
    assert!(
        (reconciled.uptime_seconds - 3600.0).abs() < 0.01,
        "{reconciled:?}"
    );
    assert!(
        (reconciled.attributed_seconds - 1200.0).abs() < 0.01,
        "{reconciled:?}"
    );
    assert!(
        (reconciled.idle_seconds - 2400.0).abs() < 0.01,
        "{reconciled:?}"
    );
    assert!(
        (reconciled.attributed_seconds + reconciled.idle_seconds - reconciled.uptime_seconds).abs()
            < 1e-6
    );
    let stored = store
        .machine_hour_reconciliation(&machine, hour)
        .await
        .unwrap()
        .expect("reconciliation row persisted");
    assert_eq!(stored, reconciled);
    let latest = store.latest_machine_heartbeats().await.unwrap();
    let heartbeat = latest
        .iter()
        .find(|heartbeat| heartbeat.machine_id == machine)
        .expect("latest heartbeat");
    assert_eq!(heartbeat.instance_type, "g5.xlarge");
    assert_eq!(heartbeat.gpu_device_share, 0.5);
    assert_eq!(heartbeat.hardware["gpus"][0]["name"], "RTX 4090");
    assert_eq!(heartbeat.uptime_seconds, 3700.0);
}

#[tokio::test]
async fn measurement_seam_persists_reported_usage_idempotently() {
    let _guard = TEST_LOCK.lock().await;
    let store = Store::connect(&db_url()).await.unwrap();
    let mut lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424313)")
        .execute(&mut *lock)
        .await
        .unwrap();
    sap_server::usage::install_ledger_sink(store.clone());
    let owner = owner(&store, "seam").await;
    let job_id = Uuid::new_v4();
    let mut report = ModelUsageReport::new("diarize", "shared-diarizer");
    report.audio_seconds = Some(3.0);
    report.gpu_seconds = 0.25;
    report.gpu_memory_gb_seconds = 0.5;
    report.cpu_seconds = 1.0;
    report.ram_gb_seconds = 2.0;
    report.machine_seconds = 0.125;
    report.mark_estimated("cpu_seconds");
    let attribution = MeasurementAttribution {
        tenant_id: Some(owner.tenant_id.0),
        app_id: Some(owner.app_id.0),
        job_id: Some(job_id),
        stage: Some("diarize".into()),
        attempt: 2,
        machine: Some("machine-seam".into()),
        key_prefix: Some(format!("seam:{job_id}")),
        ..MeasurementAttribution::default()
    };
    let context = sap_telemetry::TraceContext::new_root();
    for _ in 0..2 {
        let report = report.clone();
        let attribution = attribution.clone();
        sap_telemetry::with_trace_context(context.clone(), async {
            sap_telemetry::with_measurement_attribution(attribution, async {
                sap_telemetry::model_call::record_reported_usage(&report);
            })
            .await;
        })
        .await;
    }
    let mut rows = Vec::new();
    for _ in 0..40 {
        rows = sqlx::query_as::<_, (String, f64, String)>(
            "SELECT dimension, amount, quality FROM usage_records \
             WHERE job_id = $1 AND operation = 'diarize' ORDER BY dimension",
        )
        .bind(job_id)
        .fetch_all(store.pool())
        .await
        .unwrap();
        if rows.len() >= 5 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        rows.len(),
        5,
        "expected one row per computer resource dimension: {rows:?}"
    );
    let dimensions: Vec<&str> = rows
        .iter()
        .map(|(dimension, _, _)| dimension.as_str())
        .collect();
    assert_eq!(
        dimensions,
        vec![
            "cpu_seconds",
            "gpu_memory_gb_seconds",
            "gpu_seconds",
            "machine_seconds",
            "ram_gb_seconds"
        ]
    );
    let cpu = rows.iter().find(|(d, _, _)| d == "cpu_seconds").unwrap();
    assert_eq!(cpu.2, "estimated");
    let persisted_machine: String =
        sqlx::query_scalar("SELECT machine FROM usage_records WHERE job_id = $1 LIMIT 1")
            .bind(job_id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(persisted_machine, "machine-seam");
}
