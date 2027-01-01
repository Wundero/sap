use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{
    AppId, AudioObject, AudioObjectId, DraftMode, NetworkClass, NetworkClassifier,
    NetworkDirection, ObjectRequestKind, ResourceOwner, TenantId, usage_dimensions,
};
use sap_server::metering::{StoreAudioMeter, storage_lifecycle_once};
use sap_store::{
    NetworkTransfer, SHARED_OVERHEAD_TENANT_ID, StorageDeletionSource, StorageObjectKind,
    StorageRequestUsage, Store, TemporaryDiskUsage,
};
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;

static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn db_url() -> String {
    std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into())
}

async fn owner(store: &Store, label: &str) -> (TenantId, AppId, ResourceOwner) {
    let suffix = Uuid::new_v4().simple().to_string();
    let tenant = TenantId::new();
    store
        .create_tenant(tenant, &format!("storage-{label}-{suffix}"))
        .await
        .unwrap();
    let app = AppId::new();
    store
        .create_app(app, tenant, &format!("storage-{label}-app-{suffix}"))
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

async fn recording_for_local(store: &Store, owner: ResourceOwner) -> (Uuid, Uuid) {
    let session = store
        .create_session(owner, "local", DraftMode::Server, "audio/wav", json!({}))
        .await
        .unwrap();
    let recording = store
        .create_recording(
            owner,
            session,
            sap_domain::RecordingSource::Upload,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    (session.0, recording.0)
}

fn timestamp(hour: i64) -> String {
    format!("2026-03-01T{hour:02}:00:00.000Z")
}

#[tokio::test]
async fn local_storage_byte_hours_mid_period_deletion_and_record_retention() {
    let _guard = TEST_LOCK.lock().await;
    let store = Store::connect(&db_url()).await.unwrap();
    let (tenant, _app, owner) = owner(&store, "local").await;
    let (session_id, recording_id) = recording_for_local(&store, owner).await;
    let audio_id = AudioObjectId::new();
    let audio = AudioObject {
        id: audio_id,
        destination: "local".into(),
        object_key: format!("local-{}", audio_id.0),
        media_type: "audio/wav".into(),
        size_bytes: 1000,
    };
    store
        .create_audio_linked(owner, &audio, sap_domain::SessionId(session_id))
        .await
        .unwrap();
    // Backdate the metered lifetime start to 2026-03-01T00:00Z.
    sqlx::query(
        "UPDATE storage_objects SET created_at = $2::timestamptz, \
            last_seen_at = $2::timestamptz, last_metered_at = $2::timestamptz \
         WHERE destination = $1 AND object_key = $3",
    )
    .bind("local")
    .bind(timestamp(0))
    .bind(&audio.object_key)
    .execute(store.pool())
    .await
    .unwrap();

    store
        .settle_storage_usage(Some(&timestamp(5)))
        .await
        .unwrap();
    let amount: f64 = sqlx::query_scalar(
        "SELECT amount FROM usage_records \
         WHERE tenant_id = $1 AND operation = 'storage_audio' \
           AND dimension = 'byte_hours' AND recording_id = $2 \
           AND destination = 'local'",
    )
    .bind(tenant.0)
    .bind(recording_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(amount, 5000.0);

    // Re-running settlement with the same watermark is idempotent.
    store
        .settle_storage_usage(Some(&timestamp(5)))
        .await
        .unwrap();
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM usage_records \
         WHERE tenant_id = $1 AND operation = 'storage_audio' AND recording_id = $2",
    )
    .bind(tenant.0)
    .bind(recording_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(count, 1);

    // Second object is deleted partway through the period and billed only until deletion.
    let second_id = AudioObjectId::new();
    let second = AudioObject {
        id: second_id,
        destination: "local".into(),
        object_key: format!("local-{}", second_id.0),
        media_type: "audio/wav".into(),
        size_bytes: 200,
    };
    store
        .create_audio_linked(owner, &second, sap_domain::SessionId(session_id))
        .await
        .unwrap();
    sqlx::query(
        "UPDATE storage_objects SET created_at = $2::timestamptz, \
            last_seen_at = $2::timestamptz, last_metered_at = $2::timestamptz \
         WHERE destination = $1 AND object_key = $3",
    )
    .bind("local")
    .bind(timestamp(0))
    .bind(&second.object_key)
    .execute(store.pool())
    .await
    .unwrap();
    let storage = store
        .storage_object_by_key("local", &second.object_key)
        .await
        .unwrap()
        .unwrap();
    let outcome = store
        .mark_storage_object_deleted(
            storage.id,
            StorageDeletionSource::Internal,
            Some(&timestamp(3)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(outcome.corrected_byte_hours, 0.0);
    store
        .settle_storage_usage(Some(&timestamp(10)))
        .await
        .unwrap();
    let mid_period: f64 = sqlx::query_scalar(
        "SELECT amount FROM usage_records \
         WHERE tenant_id = $1 AND operation = 'storage_audio' AND idempotency_key LIKE $2",
    )
    .bind(tenant.0)
    .bind(format!("storage:{}:%", storage.id))
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(mid_period, 600.0, "200 bytes * 3 hours");

    // Deleting content keeps the storage record and ID for billing.
    let third_id = AudioObjectId::new();
    let third = AudioObject {
        id: third_id,
        destination: "local".into(),
        object_key: format!("local-{}", third_id.0),
        media_type: "audio/wav".into(),
        size_bytes: 64,
    };
    store
        .create_audio_linked(owner, &third, sap_domain::SessionId(session_id))
        .await
        .unwrap();
    sqlx::query("DELETE FROM audio_objects WHERE id = $1")
        .bind(third_id.0)
        .execute(store.pool())
        .await
        .unwrap();
    let retained = store
        .storage_object_by_key("local", &third.object_key)
        .await
        .unwrap()
        .expect("storage record persists after content deletion");
    assert_eq!(retained.status, "deleted");
    assert_eq!(retained.deletion_source.as_deref(), Some("internal"));
    assert_eq!(retained.object_id, Some(third_id.0));
    assert!(store.get_audio(owner, third_id).await.unwrap().is_none());
}

#[tokio::test]
async fn external_lifecycle_deletion_corrects_overaccrual_and_keeps_record() {
    let _guard = TEST_LOCK.lock().await;
    let store = Store::connect(&db_url()).await.unwrap();
    let (tenant, _app, owner) = owner(&store, "external").await;
    let (session_id, recording_id) = recording_for_local(&store, owner).await;
    let audio_id = AudioObjectId::new();
    let audio = AudioObject {
        id: audio_id,
        destination: "local".into(),
        object_key: format!("external-{}", audio_id.0),
        media_type: "audio/wav".into(),
        size_bytes: 100,
    };
    store
        .create_audio_linked(owner, &audio, sap_domain::SessionId(session_id))
        .await
        .unwrap();
    sqlx::query(
        "UPDATE storage_objects SET created_at = $2::timestamptz, \
            last_seen_at = $3::timestamptz, last_metered_at = $2::timestamptz \
         WHERE destination = $1 AND object_key = $4",
    )
    .bind("local")
    .bind(timestamp(0))
    .bind(timestamp(5))
    .bind(&audio.object_key)
    .execute(store.pool())
    .await
    .unwrap();
    // Accrue through hour 8 even though the object was last seen at hour 5.
    store
        .settle_storage_usage(Some(&timestamp(8)))
        .await
        .unwrap();
    let storage = store
        .storage_object_by_key("local", &audio.object_key)
        .await
        .unwrap()
        .unwrap();
    let outcome = store
        .mark_storage_object_missing(storage.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(outcome.corrected_byte_hours, -300.0);
    assert_eq!(outcome.deleted_at.as_deref(), Some(timestamp(5).as_str()));

    let net: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_records \
         WHERE tenant_id = $1 AND operation = 'storage_audio' AND recording_id = $2",
    )
    .bind(tenant.0)
    .bind(recording_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(net, 500.0, "only the last-seen 5 hours are billed");
    let correction_reason: String = sqlx::query_scalar(
        "SELECT correction_reason FROM usage_records \
         WHERE tenant_id = $1 AND entry_kind = 'correction' AND operation = 'storage_audio'",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(correction_reason.contains("external_lifecycle"));

    // Content deletion does not remove the accounting record or its ID.
    sqlx::query("DELETE FROM audio_objects WHERE id = $1")
        .bind(audio_id.0)
        .execute(store.pool())
        .await
        .unwrap();
    let retained = store
        .storage_object_by_key("local", &audio.object_key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(retained.id, storage.id);
    assert_eq!(retained.object_id, Some(audio_id.0));
    assert_eq!(retained.status, "deleted");
    assert_eq!(
        retained.deletion_source.as_deref(),
        Some("external_lifecycle")
    );

    // A configured external lifecycle expiry is used when it passed before detection.
    let lifecycle_id = AudioObjectId::new();
    let lifecycle = AudioObject {
        id: lifecycle_id,
        destination: "local".into(),
        object_key: format!("lifecycle-{}", lifecycle_id.0),
        media_type: "audio/wav".into(),
        size_bytes: 50,
    };
    store
        .create_audio_linked(owner, &lifecycle, sap_domain::SessionId(session_id))
        .await
        .unwrap();
    sqlx::query(
        "UPDATE storage_objects SET created_at = $2::timestamptz, \
            last_seen_at = $3::timestamptz, last_metered_at = $2::timestamptz, \
            lifecycle_expected_at = $4::timestamptz \
         WHERE destination = $1 AND object_key = $5",
    )
    .bind("local")
    .bind(timestamp(0))
    .bind(timestamp(2))
    .bind(timestamp(4))
    .bind(&lifecycle.object_key)
    .execute(store.pool())
    .await
    .unwrap();
    store
        .settle_storage_usage(Some(&timestamp(6)))
        .await
        .unwrap();
    let row = store
        .storage_object_by_key("local", &lifecycle.object_key)
        .await
        .unwrap()
        .unwrap();
    let outcome = store
        .mark_storage_object_missing(row.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(outcome.deleted_at.as_deref(), Some(timestamp(4).as_str()));
    assert_eq!(outcome.corrected_byte_hours, -100.0);
}

#[tokio::test]
async fn local_object_requests_are_counted_by_type_with_attribution_and_rollups() {
    let _guard = TEST_LOCK.lock().await;
    let store = Store::connect(&db_url()).await.unwrap();
    let (tenant, _app, owner) = owner(&store, "requests").await;
    let (session_id, recording_id) = recording_for_local(&store, owner).await;
    let root = std::env::temp_dir().join(format!("sap-metering-local-{}", Uuid::new_v4()));
    let local = LocalAudioStore::new(&root);
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), Arc::new(local) as Arc<dyn AudioStore>)]);
    let registry = AudioStoreRegistry::new("local", stores).unwrap();
    let meter = Arc::new(StoreAudioMeter::from_registry(
        store.clone(),
        &registry,
        NetworkClassifier::new(Some("us-east-1".into()), vec![]),
        Some("machine-a".into()),
    ));
    let registry = registry.with_meter(meter);
    let key = format!("request-{}", Uuid::new_v4());
    store
        .begin_storage_object(
            owner,
            Some("alice"),
            "local",
            &key,
            StorageObjectKind::Audio,
            Some(sap_domain::SessionId(session_id)),
            Some(recording_id),
        )
        .await
        .unwrap();
    let destination = registry.get("local").unwrap();
    let mut data: &[u8] = &[7_u8; 128];
    destination.put(&key, &mut data).await.unwrap();
    // Record metadata to bind the storage object's size/recording.
    let audio = AudioObject {
        id: AudioObjectId::new(),
        destination: "local".into(),
        object_key: key.clone(),
        media_type: "audio/wav".into(),
        size_bytes: 128,
    };
    store
        .create_audio_linked(owner, &audio, sap_domain::SessionId(session_id))
        .await
        .unwrap();
    destination.head(&key).await.unwrap();
    let mut reader = destination.get(&key).await.unwrap();
    tokio::io::AsyncReadExt::read_to_end(&mut reader, &mut Vec::new())
        .await
        .unwrap();
    assert_eq!(destination.list(Some(&key)).await.unwrap().len(), 1);
    destination.delete(&key).await.unwrap();

    let rows = sqlx::query(
        "SELECT request_type, count(*)::bigint AS count, max(machine) AS machine, \
                max(destination) AS destination, max(recording_id::text) AS recording \
         FROM usage_records \
         WHERE tenant_id = $1 AND operation = 'storage_object_request' \
         GROUP BY request_type ORDER BY request_type",
    )
    .bind(tenant.0)
    .fetch_all(store.pool())
    .await
    .unwrap();
    let mut counts = HashMap::new();
    for row in &rows {
        let kind: String = row.try_get("request_type").unwrap();
        let count: i64 = row.try_get("count").unwrap();
        assert_eq!(row.try_get::<String, _>("machine").unwrap(), "machine-a");
        assert_eq!(row.try_get::<String, _>("destination").unwrap(), "local");
        counts.insert(kind, count);
    }
    assert_eq!(counts.get("write"), Some(&2), "put + delete");
    assert_eq!(counts.get("read"), Some(&2), "head + get");
    assert_eq!(counts.get("list"), Some(&1));
    let local_network: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM usage_records \
         WHERE tenant_id = $1 AND operation = 'network_transfer' AND stage = 'object_storage'",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(
        local_network, 0,
        "local destinations have no network transfer"
    );

    // Ledger writes are idempotent on the same key.
    let usage = StorageRequestUsage {
        owner,
        user_ref: Some("alice".into()),
        session_id: Some(session_id),
        recording_id: Some(recording_id),
        destination: "local".into(),
        object_key: key.clone(),
        request_type: ObjectRequestKind::Read,
        count: 1.0,
        transfer_bytes: 0,
        transfer_direction: None,
        network_class: None,
        idempotency_key: format!("idempotent-request-{key}"),
        occurred_at: None,
        machine: Some("machine-a".into()),
    };
    assert!(
        store
            .record_storage_request(&usage)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .record_storage_request(&usage)
            .await
            .unwrap()
            .is_none()
    );

    store.rebuild_usage_rollups(None, None).await.unwrap();
    let detail: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_records WHERE tenant_id = $1",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    for granularity in ["hour", "day"] {
        let rollup: f64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_rollups \
             WHERE tenant_id = $1 AND granularity = $2",
        )
        .bind(tenant.0)
        .bind(granularity)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(
            rollup, detail,
            "rollup rebuild matches detail for {granularity}"
        );
    }
    let rollup_with_destination: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM usage_rollups \
         WHERE tenant_id = $1 AND operation = 'storage_object_request' \
           AND destination = 'local' AND request_type IS NOT NULL",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(rollup_with_destination > 0);
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn abandoned_multipart_uploads_are_counted_until_cleanup() {
    let _guard = TEST_LOCK.lock().await;
    let store = Store::connect(&db_url()).await.unwrap();
    let (tenant, _app, owner) = owner(&store, "multipart").await;
    let (session_id, recording_id) = recording_for_local(&store, owner).await;
    let key = format!("multipart-{}", Uuid::new_v4());
    store
        .begin_storage_object(
            owner,
            None,
            "remote",
            &key,
            StorageObjectKind::Audio,
            Some(sap_domain::SessionId(session_id)),
            Some(recording_id),
        )
        .await
        .unwrap();
    let aborted_id = store
        .begin_multipart_for_object("remote", &key, "upload-1")
        .await
        .unwrap()
        .unwrap();
    store
        .record_multipart_part("remote", &key, "upload-1", 500)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE storage_multipart_uploads SET started_at = $2::timestamptz, \
            last_activity_at = $2::timestamptz, last_metered_at = $2::timestamptz \
         WHERE id = $1",
    )
    .bind(aborted_id)
    .bind(timestamp(0))
    .execute(store.pool())
    .await
    .unwrap();
    store
        .abort_multipart_upload(aborted_id, Some(&timestamp(2)))
        .await
        .unwrap();
    store
        .settle_storage_usage(Some(&timestamp(5)))
        .await
        .unwrap();
    let aborted_amount: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_records \
         WHERE tenant_id = $1 AND operation = 'storage_multipart' \
           AND idempotency_key LIKE $2",
    )
    .bind(tenant.0)
    .bind(format!("storage_multipart:{aborted_id}:%"))
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(aborted_amount, 1000.0, "500 bytes * 2 hours until abort");

    let key2 = format!("multipart-{}", Uuid::new_v4());
    store
        .begin_storage_object(
            owner,
            None,
            "remote",
            &key2,
            StorageObjectKind::Audio,
            Some(sap_domain::SessionId(session_id)),
            Some(recording_id),
        )
        .await
        .unwrap();
    let active_id = store
        .begin_multipart_for_object("remote", &key2, "upload-2")
        .await
        .unwrap()
        .unwrap();
    store
        .record_multipart_part("remote", &key2, "upload-2", 300)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE storage_multipart_uploads SET started_at = $2::timestamptz, \
            last_activity_at = $2::timestamptz, last_metered_at = $2::timestamptz \
         WHERE id = $1",
    )
    .bind(active_id)
    .bind(timestamp(0))
    .execute(store.pool())
    .await
    .unwrap();
    store
        .settle_storage_usage(Some(&timestamp(5)))
        .await
        .unwrap();
    let stale = store.abandoned_multipart_uploads(3600, 100).await.unwrap();
    assert!(stale.iter().any(|upload| upload.id == active_id));
    store
        .abort_multipart_upload(active_id, Some(&timestamp(8)))
        .await
        .unwrap();
    store
        .settle_storage_usage(Some(&timestamp(10)))
        .await
        .unwrap();
    let active_amount: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_records \
         WHERE tenant_id = $1 AND operation = 'storage_multipart' \
           AND idempotency_key LIKE $2",
    )
    .bind(tenant.0)
    .bind(format!("storage_multipart:{active_id}:%"))
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(
        active_amount, 2400.0,
        "300 bytes counted for 5 hours active plus 3 hours until abort"
    );
    assert!(
        !store
            .abandoned_multipart_uploads(3600, 100)
            .await
            .unwrap()
            .iter()
            .any(|upload| upload.id == active_id)
    );
}

#[tokio::test]
async fn network_classes_shared_overhead_and_temporary_disk() {
    let _guard = TEST_LOCK.lock().await;
    let store = Store::connect(&db_url()).await.unwrap();
    sqlx::query("DELETE FROM shared_storage_metering")
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM usage_records WHERE operation = 'shared_storage'")
        .execute(store.pool())
        .await
        .unwrap();
    let (tenant, _app, owner) = owner(&store, "network").await;
    let (session_id, recording_id) = recording_for_local(&store, owner).await;

    for (category, direction, class, bytes) in [
        (
            "upload",
            NetworkDirection::In,
            NetworkClass::Internet,
            10_u64,
        ),
        (
            "download",
            NetworkDirection::Out,
            NetworkClass::Internet,
            20,
        ),
        (
            "websocket",
            NetworkDirection::In,
            NetworkClass::SameRegion,
            30,
        ),
        (
            "websocket",
            NetworkDirection::Out,
            NetworkClass::SameRegion,
            40,
        ),
        ("webhook", NetworkDirection::Out, NetworkClass::Internet, 50),
        (
            "model_call",
            NetworkDirection::Out,
            NetworkClass::OtherRegion,
            60,
        ),
        (
            "speaker_source",
            NetworkDirection::In,
            NetworkClass::Internet,
            70,
        ),
    ] {
        store
            .record_network_transfer(&NetworkTransfer {
                owner,
                category: category.into(),
                direction,
                class,
                bytes,
                destination: Some("dest".into()),
                user_ref: Some("alice".into()),
                job_id: None,
                session_id: Some(session_id),
                recording_id: Some(recording_id),
                conversation_id: None,
                idempotency_key: format!("network-test:{category}:{}", direction.as_str()),
                occurred_at: Some(timestamp(1)),
                machine: Some("machine-b".into()),
                model: (category == "model_call").then(|| "llm".into()),
                quality: sap_domain::UsageQuality::Measured,
            })
            .await
            .unwrap();
    }
    let rows = sqlx::query(
        "SELECT stage, direction, network_class, amount, destination \
         FROM usage_records WHERE tenant_id = $1 AND operation = 'network_transfer' \
         ORDER BY amount",
    )
    .bind(tenant.0)
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(rows.len(), 7);
    let classes: Vec<String> = rows
        .iter()
        .map(|row| row.try_get("network_class").unwrap())
        .collect();
    assert!(classes.contains(&"internet".to_owned()));
    assert!(classes.contains(&"same_region".to_owned()));
    assert!(classes.contains(&"other_region".to_owned()));
    let stages: Vec<String> = rows
        .iter()
        .map(|row| row.try_get("stage").unwrap())
        .collect();
    for stage in [
        "upload",
        "download",
        "websocket",
        "webhook",
        "model_call",
        "speaker_source",
    ] {
        assert!(stages.iter().any(|value| value == stage), "missing {stage}");
    }

    // Temporary audio disk is tenant-billable job usage.
    let job_id = Uuid::now_v7();
    store
        .record_temporary_disk_usage(&TemporaryDiskUsage {
            owner,
            user_ref: Some("alice".into()),
            job_id: Some(job_id),
            session_id: Some(session_id),
            recording_id: Some(recording_id),
            bytes: 1000,
            started_at: timestamp(0),
            ended_at: timestamp(3),
            idempotency_key: Some(format!("temp-disk-{job_id}")),
            machine: Some("machine-b".into()),
        })
        .await
        .unwrap();
    let temp = sqlx::query(
        "SELECT amount, billable, job_id FROM usage_records \
         WHERE tenant_id = $1 AND operation = 'temporary_disk'",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(temp.try_get::<f64, _>("amount").unwrap(), 3000.0);
    assert!(temp.try_get::<bool, _>("billable").unwrap());
    assert_eq!(
        temp.try_get::<Option<Uuid>, _>("job_id").unwrap(),
        Some(job_id)
    );

    // Shared database and model-cache storage is non-billable overhead under the
    // reserved system tenant, never under the real tenant.
    assert!(
        store
            .sample_shared_storage("model_cache", 1000, Some(&timestamp(0)))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .sample_shared_storage("model_cache", 2000, Some(&timestamp(2)))
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .sample_shared_storage("database", 500, Some(&timestamp(0)))
            .await
            .unwrap()
            .is_none()
    );
    store
        .sample_shared_storage("database", 700, Some(&timestamp(1)))
        .await
        .unwrap();
    let shared = sqlx::query(
        "SELECT destination, amount, billable, overhead_cause, tenant_id, app_id \
         FROM usage_records WHERE operation = 'shared_storage' ORDER BY destination",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(shared.len(), 2);
    for row in &shared {
        assert_eq!(
            row.try_get::<Uuid, _>("tenant_id").unwrap(),
            SHARED_OVERHEAD_TENANT_ID.0
        );
        assert_eq!(row.try_get::<Option<Uuid>, _>("app_id").unwrap(), None);
        assert!(!row.try_get::<bool, _>("billable").unwrap());
        assert_eq!(
            row.try_get::<String, _>("overhead_cause").unwrap(),
            "shared_service"
        );
    }
    let model_cache: f64 = shared
        .iter()
        .find(|row| row.try_get::<String, _>("destination").unwrap() == "model_cache")
        .unwrap()
        .try_get("amount")
        .unwrap();
    assert_eq!(model_cache, 2000.0, "1000 bytes * 2 hours");
    let database: f64 = shared
        .iter()
        .find(|row| row.try_get::<String, _>("destination").unwrap() == "database")
        .unwrap()
        .try_get("amount")
        .unwrap();
    assert_eq!(database, 500.0, "500 bytes * 1 hour");

    let real_tenant_shared: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM usage_records \
         WHERE tenant_id = $1 AND operation = 'shared_storage'",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(
        real_tenant_shared, 0,
        "shared storage is never tenant usage"
    );

    store.rebuild_usage_rollups(None, None).await.unwrap();
    let detail_tenant: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_records WHERE tenant_id = $1",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    let rollup_tenant: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_rollups \
         WHERE tenant_id = $1 AND granularity = 'hour'",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(detail_tenant, rollup_tenant);
    let overhead_rollup: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM usage_rollups \
         WHERE tenant_id = $1 AND operation = 'shared_storage' AND NOT billable \
           AND overhead_cause = 'shared_service'",
    )
    .bind(SHARED_OVERHEAD_TENANT_ID.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(overhead_rollup > 0);
    let _ = usage_dimensions::BYTE_HOURS;
}

#[tokio::test]
async fn periodic_check_detects_external_local_deletion() {
    let _guard = TEST_LOCK.lock().await;
    let store = Store::connect(&db_url()).await.unwrap();
    let (_tenant, _app, owner) = owner(&store, "sweep").await;
    let (session_id, recording_id) = recording_for_local(&store, owner).await;
    let root = std::env::temp_dir().join(format!("sap-metering-sweep-{}", Uuid::new_v4()));
    let local = LocalAudioStore::new(&root);
    let stores: HashMap<String, Arc<dyn AudioStore>> = HashMap::from([(
        "local".to_owned(),
        Arc::new(local.clone()) as Arc<dyn AudioStore>,
    )]);
    let registry = AudioStoreRegistry::new("local", stores).unwrap();
    let meter = Arc::new(StoreAudioMeter::from_registry(
        store.clone(),
        &registry,
        NetworkClassifier::default(),
        Some("sweeper".into()),
    ));
    let registry = registry.with_meter(meter);

    let audio_id = AudioObjectId::new();
    let key = format!("sweep-{}", audio_id.0);
    let audio = AudioObject {
        id: audio_id,
        destination: "local".into(),
        object_key: key.clone(),
        media_type: "audio/wav".into(),
        size_bytes: 80,
    };
    store
        .begin_storage_object(
            owner,
            None,
            "local",
            &key,
            StorageObjectKind::Audio,
            Some(sap_domain::SessionId(session_id)),
            Some(recording_id),
        )
        .await
        .unwrap();
    let mut data: &[u8] = &[1_u8; 80];
    registry
        .get("local")
        .unwrap()
        .put(&key, &mut data)
        .await
        .unwrap();
    store
        .create_audio_linked(owner, &audio, sap_domain::SessionId(session_id))
        .await
        .unwrap();
    sqlx::query(
        "UPDATE storage_objects SET created_at = $2::timestamptz, \
            last_seen_at = $3::timestamptz, last_metered_at = $2::timestamptz \
         WHERE destination = 'local' AND object_key = $1",
    )
    .bind(&key)
    .bind(timestamp(0))
    .bind(timestamp(5))
    .execute(store.pool())
    .await
    .unwrap();
    store
        .settle_storage_usage(Some(&timestamp(8)))
        .await
        .unwrap();
    // Simulate an external lifecycle rule deleting the bytes outside sap.
    std::fs::remove_file(root.join(&key)).unwrap();
    storage_lifecycle_once(&store, &registry).await;
    let row = store
        .storage_object_by_key("local", &key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, "deleted");
    assert_eq!(row.deletion_source.as_deref(), Some("external_lifecycle"));
    let net: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_records \
         WHERE recording_id = $1 AND operation = 'storage_audio'",
    )
    .bind(recording_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(net, 400.0, "80 bytes * 5 last-seen hours");
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn s3_compatible_accounting_for_multipart_requests_and_transfers() {
    let _guard = TEST_LOCK.lock().await;
    let Ok(endpoint) = std::env::var("TEST_S3_ENDPOINT") else {
        return;
    };
    let bucket = std::env::var("TEST_S3_BUCKET").unwrap_or_else(|_| "my-bucket".into());
    let region = std::env::var("TEST_S3_REGION").unwrap_or_else(|_| "us-east-1".into());
    let access = std::env::var("TEST_S3_ACCESS_KEY").unwrap_or_else(|_| "admin".into());
    let secret = std::env::var("TEST_S3_SECRET_KEY").unwrap_or_else(|_| "secret".into());
    let store = Store::connect(&db_url()).await.unwrap();
    let (tenant, _app, owner) = owner(&store, "s3").await;
    let (session_id, recording_id) = recording_for_local(&store, owner).await;
    let s3 = sap_audio_store::S3AudioStore::new(
        endpoint.clone(),
        bucket,
        region,
        sap_audio_store::S3Credentials::new(access, secret),
    )
    .unwrap();
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("archive".to_owned(), Arc::new(s3) as Arc<dyn AudioStore>)]);
    let classifier = NetworkClassifier::new(Some("us-east-1".into()), vec![]);
    let mut registry = AudioStoreRegistry::new("archive", stores).unwrap();
    let metadata: HashMap<String, sap_audio_store::AudioDestinationInfo> = HashMap::from([(
        "archive".into(),
        sap_audio_store::AudioDestinationInfo {
            remote: true,
            network_class: classifier.classify_url(&endpoint),
            lifecycle_seconds: Some(86_400),
        },
    )]);
    registry = registry.with_metadata(metadata, classifier);
    let meter = Arc::new(StoreAudioMeter::from_registry(
        store.clone(),
        &registry,
        NetworkClassifier::new(Some("us-east-1".into()), vec![]),
        Some("s3-worker".into()),
    ));
    let registry = registry.with_meter(meter);
    let key = format!("sap-tests/storage-{}", Uuid::new_v4());
    store
        .begin_storage_object(
            owner,
            Some("bob"),
            "archive",
            &key,
            StorageObjectKind::Audio,
            Some(sap_domain::SessionId(session_id)),
            Some(recording_id),
        )
        .await
        .unwrap();
    let data: Vec<u8> = (0..9 * 1024 * 1024)
        .map(|index| (index % 251) as u8)
        .collect();
    let destination = registry.get("archive").unwrap();
    let mut reader: &[u8] = &data;
    let meta = destination.put(&key, &mut reader).await.unwrap();
    assert_eq!(meta.size, data.len() as u64);
    let audio = AudioObject {
        id: AudioObjectId::new(),
        destination: "archive".into(),
        object_key: key.clone(),
        media_type: "audio/wav".into(),
        size_bytes: data.len() as i64,
    };
    store
        .create_audio_linked(owner, &audio, sap_domain::SessionId(session_id))
        .await
        .unwrap();
    let mut stream = destination.get(&key).await.unwrap();
    let mut read = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut stream, &mut read)
        .await
        .unwrap();
    drop(stream);
    tokio::time::sleep(Duration::from_millis(150)).await;
    destination.delete(&key).await.unwrap();

    let writes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM usage_records \
         WHERE tenant_id = $1 AND operation = 'storage_object_request' \
           AND request_type = 'write' AND destination = 'archive'",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(writes >= 4, "multipart create + parts + complete + delete");
    let multipart: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM storage_multipart_uploads \
         WHERE destination = 'archive' AND object_key = $1 AND status = 'completed' \
           AND size_bytes = $2",
    )
    .bind(&key)
    .bind(data.len() as i64)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(multipart, 1);
    let out_bytes: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_records \
         WHERE tenant_id = $1 AND operation = 'network_transfer' \
           AND stage = 'object_storage' AND direction = 'out' AND destination = 'archive'",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(out_bytes, data.len() as f64);
    let in_bytes: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_records \
         WHERE tenant_id = $1 AND operation = 'network_transfer' \
           AND stage = 'object_storage' AND direction = 'in' AND destination = 'archive'",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(in_bytes, data.len() as f64);
    let _ = destination.delete(&key).await;
}

#[tokio::test]
async fn api_upload_records_client_network_and_storage_request() {
    let _guard = TEST_LOCK.lock().await;
    let store = Store::connect(&db_url()).await.unwrap();
    let (tenant, app, _owner) = owner(&store, "api-network").await;
    store.allow_destination(app, "local").await.unwrap();
    let secret = sap_server::auth::generate_api_key("sapk_");
    let app_principal = store.app_principal(app).await.unwrap().unwrap();
    store
        .create_api_key(
            sap_domain::ApiKeyId::new(),
            app_principal,
            &sap_server::auth::hash_credential(&secret),
            "member",
            &sap_server::auth::all_scopes()
                .into_iter()
                .collect::<Vec<_>>(),
            None,
        )
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("sap-api-network-{}", Uuid::new_v4()));
    let local = LocalAudioStore::new(&root);
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), Arc::new(local) as Arc<dyn AudioStore>)]);
    let classifier = NetworkClassifier::new(Some("us-east-1".into()), vec![])
        .with_client_class(NetworkClass::SameRegion);
    let registry = AudioStoreRegistry::new("local", stores)
        .unwrap()
        .with_metadata(
            HashMap::from([(
                "local".into(),
                sap_audio_store::AudioDestinationInfo {
                    remote: false,
                    network_class: NetworkClass::SameRegion,
                    lifecycle_seconds: None,
                },
            )]),
            classifier.clone(),
        );
    let meter = Arc::new(StoreAudioMeter::from_registry(
        store.clone(),
        &registry,
        classifier.clone(),
        Some("api-machine".into()),
    ));
    let registry = registry.with_meter(meter);
    let state = sap_server::api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        cluster: None,
        shutdown: Default::default(),
        store: store.clone(),
        auth: sap_server::auth::AuthService::new(
            store.clone(),
            sap_server::auth::AuthMode::Required,
        ),
        audio_stores: registry,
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
    let server = tokio::spawn(async move {
        axum::serve(listener, sap_server::api::router(state))
            .await
            .unwrap()
    });
    let client = reqwest::Client::new();
    let base = format!("http://{address}");
    let upload = client
        .post(format!("{base}/v1/audio"))
        .bearer_auth(&secret)
        .body(vec![5_u8; 4])
        .send()
        .await
        .unwrap();
    assert_eq!(upload.status(), 200);
    let upload_bytes: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_records \
         WHERE tenant_id = $1 AND operation = 'network_transfer' \
           AND stage = 'upload' AND direction = 'in' AND network_class = 'same_region'",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(upload_bytes, 4.0);
    let requests: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM usage_records \
         WHERE tenant_id = $1 AND operation = 'storage_object_request' AND destination = 'local' \
           AND request_type = 'write'",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(requests, 1);
    server.abort();
    let _ = std::fs::remove_dir_all(root);
}
