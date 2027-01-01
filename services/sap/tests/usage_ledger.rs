use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{
    ApiKeyId, AppId, DraftMode, OverheadCause, RecordingId, RecordingSource, ResourceOwner,
    TenantId, UsageQuality, usage_dimensions,
};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, all_scopes, generate_api_key, hash_credential};
use sap_store::{NewUsageRecord, Store};
use serde_json::{Value, json};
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
        .create_tenant(tenant, &format!("ledger-{label}-{suffix}"))
        .await
        .unwrap();
    let app = AppId::new();
    store
        .create_app(app, tenant, &format!("ledger-{label}-app-{suffix}"))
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

#[tokio::test]
async fn ledger_reconciles_attribution_corrections_and_deleted_recordings() {
    let _guard = TEST_LOCK.lock().await;
    let store = Store::connect(&db_url()).await.unwrap();
    let mut lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424301)")
        .execute(&mut *lock)
        .await
        .unwrap();
    let (tenant, app, owner) = owner(&store, "reconcile").await;
    let session = store
        .create_session(owner, "local", DraftMode::Server, "audio/webm", json!({}))
        .await
        .unwrap();
    let recording = store
        .create_recording(
            owner,
            session,
            RecordingSource::Upload,
            Some("secret title"),
            None,
            None,
        )
        .await
        .unwrap();
    let conversation_session = store
        .create_session(owner, "local", DraftMode::Server, "audio/webm", json!({}))
        .await
        .unwrap();
    let conversation = store
        .create_conversation(owner, conversation_session, json!({}))
        .await
        .unwrap();
    let alice = store.resolve_app_user(owner, "alice").await.unwrap();
    assert_eq!(
        alice,
        store.resolve_app_user(owner, "alice").await.unwrap(),
        "same app user reference reuses one stable id"
    );
    let (_, _other_app, other_owner) = {
        let suffix = Uuid::new_v4().simple().to_string();
        let other_app = AppId::new();
        store
            .create_app(other_app, tenant, &format!("other-{suffix}"))
            .await
            .unwrap();
        (
            tenant,
            other_app,
            ResourceOwner {
                tenant_id: tenant,
                app_id: other_app,
            },
        )
    };
    assert_ne!(
        alice,
        store.resolve_app_user(other_owner, "alice").await.unwrap(),
        "same reference in another app is another user"
    );

    let first = store
        .append_usage_record(
            &NewUsageRecord::new(
                owner,
                "transcribe",
                usage_dimensions::AUDIO_SECONDS,
                10.0,
                UsageQuality::Measured,
            )
            .key("reconcile:first")
            .user_ref(Some("alice"))
            .session(session.0)
            .recording(recording.0),
        )
        .await
        .unwrap()
        .expect("first record inserted");
    store
        .append_usage_record(
            &NewUsageRecord::new(
                owner,
                "transcribe",
                usage_dimensions::AUDIO_SECONDS,
                5.0,
                UsageQuality::Estimated,
            )
            .key("reconcile:unattributed")
            .session(session.0)
            .recording(recording.0),
        )
        .await
        .unwrap();
    store
        .append_usage_record(
            &NewUsageRecord::new(
                owner,
                "chat",
                usage_dimensions::TOKENS,
                100.0,
                UsageQuality::Estimated,
            )
            .key("reconcile:chat")
            .user_ref(Some("alice"))
            .conversation(conversation.0)
            .session(conversation_session.0),
        )
        .await
        .unwrap();
    store
        .append_usage_record(
            &NewUsageRecord::new(
                owner,
                "shadow_evaluate",
                usage_dimensions::AUDIO_SECONDS,
                7.0,
                UsageQuality::Estimated,
            )
            .key("reconcile:shadow")
            .user_ref(Some("alice"))
            .session(session.0)
            .recording(recording.0)
            .overhead(OverheadCause::ShadowModel),
        )
        .await
        .unwrap();
    store
        .append_usage_record(
            &NewUsageRecord::new(
                owner,
                "transcribe",
                usage_dimensions::AUDIO_SECONDS,
                -2.0,
                UsageQuality::Measured,
            )
            .key("reconcile:correction")
            .user_ref(Some("alice"))
            .session(session.0)
            .recording(recording.0)
            .correction(Some(first), "billing correction"),
        )
        .await
        .unwrap();

    let total: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_records \
         WHERE tenant_id = $1 AND dimension = 'audio_seconds'",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(total, 20.0);
    let billable: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_records \
         WHERE tenant_id = $1 AND dimension = 'audio_seconds' AND billable",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(billable, 13.0);
    let by_app: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_records \
         WHERE tenant_id = $1 AND app_id = $2 AND dimension = 'audio_seconds'",
    )
    .bind(tenant.0)
    .bind(app.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(by_app, total);
    let by_recording: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_records \
         WHERE tenant_id = $1 AND recording_id = $2 AND dimension = 'audio_seconds'",
    )
    .bind(tenant.0)
    .bind(recording.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(by_recording, total);
    let attributed_alice: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_records \
         WHERE tenant_id = $1 AND app_user_id = $2 AND dimension = 'audio_seconds'",
    )
    .bind(tenant.0)
    .bind(alice)
    .fetch_one(store.pool())
    .await
    .unwrap();
    let unattributed: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_records \
         WHERE tenant_id = $1 AND app_user_id IS NULL AND dimension = 'audio_seconds'",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(attributed_alice, 15.0);
    assert_eq!(unattributed, 5.0);
    assert_eq!(attributed_alice + unattributed, total);
    let overhead_billable: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM usage_records \
         WHERE tenant_id = $1 AND overhead_cause = 'shadow_model' AND billable",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(overhead_billable, 0);
    let original_amount: f64 = sqlx::query_scalar("SELECT amount FROM usage_records WHERE id = $1")
        .bind(first)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(
        original_amount, 10.0,
        "corrections append instead of updating"
    );

    // Metadata columns must never carry recording titles or content.
    let sensitive_columns: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns \
         WHERE table_name = 'usage_records' AND column_name IN ('title', 'content', 'user_ref')",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(sensitive_columns, 0);

    let before_delete: i64 =
        sqlx::query_scalar("SELECT count(*) FROM usage_records WHERE recording_id = $1")
            .bind(recording.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
    store
        .delete_recording(owner, RecordingId(recording.0))
        .await
        .unwrap();
    let after_delete: i64 =
        sqlx::query_scalar("SELECT count(*) FROM usage_records WHERE recording_id = $1")
            .bind(recording.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(before_delete, after_delete);
    assert!(after_delete >= 3);
}

#[tokio::test]
async fn idempotent_usage_and_rollup_rebuild_match_detail() {
    let _guard = TEST_LOCK.lock().await;
    let store = Store::connect(&db_url()).await.unwrap();
    let mut lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424302)")
        .execute(&mut *lock)
        .await
        .unwrap();
    let (tenant, _app, owner) = owner(&store, "idempotent").await;
    let record = NewUsageRecord::new(
        owner,
        "transcribe",
        usage_dimensions::AUDIO_SECONDS,
        3.0,
        UsageQuality::Measured,
    )
    .key("idempotent:same-key");
    assert!(
        store.append_usage_record(&record).await.unwrap().is_some(),
        "first append writes"
    );
    assert!(
        store.append_usage_record(&record).await.unwrap().is_none(),
        "retry is a no-op"
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM usage_records WHERE tenant_id = $1")
        .bind(tenant.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(count, 1);
    let rollup_sum: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_rollups \
         WHERE tenant_id = $1 AND granularity = 'hour'",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(rollup_sum, 3.0);

    let rebuilt = store.rebuild_usage_rollups(None, None).await.unwrap();
    assert!(rebuilt.hourly > 0);
    assert!(rebuilt.daily > 0);
    let detail: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_records WHERE tenant_id = $1",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    for granularity in ["hour", "day"] {
        let sum: f64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_rollups \
             WHERE tenant_id = $1 AND granularity = $2",
        )
        .bind(tenant.0)
        .bind(granularity)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(sum, detail, "rollup {granularity} matches detail");
    }
}

#[tokio::test]
async fn detail_and_rollup_retention_are_independent() {
    let _guard = TEST_LOCK.lock().await;
    let store = Store::connect(&db_url()).await.unwrap();
    let mut lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424303)")
        .execute(&mut *lock)
        .await
        .unwrap();
    let (tenant, _app, owner) = owner(&store, "retention").await;
    let old_time: String = sqlx::query_scalar(
        "SELECT to_char((now() - interval '10 days') AT TIME ZONE 'UTC', \
         'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    store
        .append_usage_record(
            &NewUsageRecord::new(
                owner,
                "upload_audio",
                usage_dimensions::BYTES,
                10.0,
                UsageQuality::Measured,
            )
            .key("retention:old")
            .occurred_at(&old_time),
        )
        .await
        .unwrap();
    store
        .append_usage_record(
            &NewUsageRecord::new(
                owner,
                "upload_audio",
                usage_dimensions::BYTES,
                20.0,
                UsageQuality::Measured,
            )
            .key("retention:new"),
        )
        .await
        .unwrap();
    store.rebuild_usage_rollups(None, None).await.unwrap();

    let deleted_detail = store
        .prune_usage_detail(Duration::from_secs(24 * 60 * 60))
        .await
        .unwrap();
    assert!(deleted_detail >= 1);
    let detail_keys: Vec<String> =
        sqlx::query_scalar("SELECT idempotency_key FROM usage_records WHERE tenant_id = $1")
            .bind(tenant.0)
            .fetch_all(store.pool())
            .await
            .unwrap();
    assert_eq!(detail_keys, vec!["retention:new"]);
    let old_rollup_still_present: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM usage_rollups WHERE tenant_id = $1 AND granularity = 'day'",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(
        old_rollup_still_present, 2,
        "detail retention must not prune rollups"
    );

    let deleted_rollups = store
        .prune_usage_rollups(Duration::from_secs(5 * 24 * 60 * 60))
        .await
        .unwrap();
    assert!(deleted_rollups >= 2);
    let remaining_rollup_sum: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount), 0)::float8 FROM usage_rollups WHERE tenant_id = $1",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(remaining_rollup_sum, 40.0, "recent rollups remain");
}

#[tokio::test]
async fn app_key_user_reference_is_attributed_and_grants_keep_binding() {
    let _guard = TEST_LOCK.lock().await;
    let url = db_url();
    let store = Store::connect(&url).await.unwrap();
    let mut lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424304)")
        .execute(&mut *lock)
        .await
        .unwrap();
    let (tenant, app, owner) = owner(&store, "api").await;
    store.allow_destination(app, "local").await.unwrap();
    let secret = generate_api_key("sapk_");
    let app_principal = store
        .app_principal(app)
        .await
        .unwrap()
        .expect("app principal");
    store
        .create_api_key(
            ApiKeyId::new(),
            app_principal,
            &hash_credential(&secret),
            "member",
            &all_scopes().into_iter().collect::<Vec<_>>(),
            None,
        )
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("sap-ledger-api-{}", Uuid::new_v4()));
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
    let client = reqwest::Client::new();
    let base = format!("http://{address}");

    let response = client
        .post(format!("{base}/v1/audio"))
        .bearer_auth(&secret)
        .header(sap_server::auth::USER_REFERENCE_HEADER, "alice")
        .body(vec![1_u8; 4])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let upload: Value = response.json().await.unwrap();
    let recording_id: Uuid = upload["recording_id"].as_str().unwrap().parse().unwrap();
    let alice = store.resolve_app_user(owner, "alice").await.unwrap();
    let attributed: Option<Uuid> = sqlx::query_scalar(
        "SELECT app_user_id FROM usage_records \
         WHERE tenant_id = $1 AND recording_id = $2 AND operation = 'upload_audio'",
    )
    .bind(tenant.0)
    .bind(recording_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(attributed, Some(alice));

    let second = client
        .post(format!("{base}/v1/audio"))
        .bearer_auth(&secret)
        .header(sap_server::auth::USER_REFERENCE_HEADER, "alice")
        .body(vec![2_u8; 4])
        .send()
        .await
        .unwrap();
    assert_eq!(second.status(), 200);
    let second: Value = second.json().await.unwrap();
    let second_recording: Uuid = second["recording_id"].as_str().unwrap().parse().unwrap();
    let second_user: Option<Uuid> =
        sqlx::query_scalar("SELECT app_user_id FROM usage_records WHERE recording_id = $1")
            .bind(second_recording)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(
        second_user,
        Some(alice),
        "user id is stable across requests"
    );

    let unattributed = client
        .post(format!("{base}/v1/audio"))
        .bearer_auth(&secret)
        .body(vec![3_u8; 4])
        .send()
        .await
        .unwrap();
    assert_eq!(unattributed.status(), 200);
    let unattributed: Value = unattributed.json().await.unwrap();
    let unattributed_recording: Uuid = unattributed["recording_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let unattributed_user: Option<Uuid> =
        sqlx::query_scalar("SELECT app_user_id FROM usage_records WHERE recording_id = $1")
            .bind(unattributed_recording)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(
        unattributed_user, None,
        "missing user reference stays unattributed"
    );

    let invalid = client
        .post(format!("{base}/v1/audio"))
        .bearer_auth(&secret)
        .header(sap_server::auth::USER_REFERENCE_HEADER, "")
        .body(vec![4_u8; 4])
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), 400);

    // A delegated grant keeps its own user binding even if a header is supplied.
    let created: Value = client
        .post(format!("{base}/v1/recordings"))
        .bearer_auth(&secret)
        .header(sap_server::auth::USER_REFERENCE_HEADER, "header-bob")
        .json(&json!({
            "source": "upload",
            "expected_size_bytes": 5,
            "grant": {"user_ref": "grant-alice"}
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let rec_id: Uuid = created["id"].as_str().unwrap().parse().unwrap();
    let grant_token = created["grant"]["token"].as_str().unwrap().to_owned();
    let frame = sap_server::upload::encode_chunk(0, 0, 0, b"hello");
    let chunk_response = client
        .post(format!("{base}/v1/recordings/{rec_id}/chunks"))
        .bearer_auth(&grant_token)
        .header(sap_server::auth::USER_REFERENCE_HEADER, "header-bob")
        .body(frame)
        .send()
        .await
        .unwrap();
    assert_eq!(chunk_response.status(), 200);
    let grant_alice = store.resolve_app_user(owner, "grant-alice").await.unwrap();
    let chunk_user: Option<Uuid> = sqlx::query_scalar(
        "SELECT app_user_id FROM usage_records \
         WHERE tenant_id = $1 AND session_id = (SELECT session_id FROM recordings WHERE id = $2) \
           AND operation = 'upload_chunk'",
    )
    .bind(tenant.0)
    .bind(rec_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(chunk_user, Some(grant_alice));

    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}
