use std::collections::HashMap;
use std::sync::Arc;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{ApiKeyId, AppId, AudioObject, AudioObjectId, DraftMode, TenantId};
use sap_processing::{ComplianceLevel, DeploymentCompliance};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, all_scopes, generate_api_key, hash_credential};
use sap_server::compliance::RuntimeCompliance;
use sap_server::config::{AuditConfig, AuditSinkConfig};
use sap_store::Store;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn app_key(store: &Store, app_id: AppId, scopes: &[String]) -> String {
    let principal = store.app_principal(app_id).await.unwrap().unwrap();
    let secret = generate_api_key("sapk_");
    store
        .create_api_key(
            ApiKeyId::new(),
            principal,
            &hash_credential(&secret),
            "member",
            scopes,
            None,
        )
        .await
        .unwrap();
    secret
}

struct Setup {
    _guard: tokio::sync::MutexGuard<'static, ()>,
    store: Store,
    member_key: String,
    override_key: String,
    root: std::path::PathBuf,
}

async fn setup(lock: i64, suffix: &str) -> Setup {
    static TEST_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    let guard = TEST_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await;
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let _ = lock;
    let unique = uuid::Uuid::new_v4().simple().to_string();
    let tenant = TenantId::new();
    store
        .create_tenant(tenant, &format!("audit-tenant-{suffix}-{unique}"))
        .await
        .unwrap();
    let app = AppId::new();
    store
        .create_app(app, tenant, &format!("audit-app-{suffix}-{unique}"))
        .await
        .unwrap();
    store.allow_destination(app, "local").await.unwrap();
    let member_key = app_key(
        &store,
        app,
        &[
            "live:use".to_owned(),
            "jobs:read".to_owned(),
            "audio:write".to_owned(),
        ],
    )
    .await;
    let override_key = app_key(&store, app, &all_scopes().into_iter().collect::<Vec<_>>()).await;
    let root = std::env::temp_dir().join(format!("sap-audit-api-{unique}"));
    Setup {
        _guard: guard,
        store,
        member_key,
        override_key,
        root,
    }
}

fn router(store: Store, root: &std::path::Path, audit: AuditConfig) -> axum::Router {
    let local = Arc::new(LocalAudioStore::new(root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    api::router(api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        store: store.clone(),
        auth: AuthService::new(store, AuthMode::Required),
        audio_stores: AudioStoreRegistry::new("local", stores).unwrap(),
        embedder: None,
        live_transcriber: None,
        pipeline: None,
        tts: None,
        agent: None,
        acoustic_wake: None,
        models: None,
        compliance: RuntimeCompliance {
            settings: DeploymentCompliance {
                default_level: ComplianceLevel::Private,
                loosest_level: ComplianceLevel::Baa,
                require_override_reason: true,
            },
            ..RuntimeCompliance::default()
        },
        audit,
        settings: Default::default(),
        email: None,
        scheduling: Default::default(),
        shutdown: Default::default(),
        cluster: None,
        speaker_sources: Default::default(),
    })
}

async fn serve(router: axum::Router) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (address, server)
}

#[tokio::test]
async fn session_audit_is_lookup_filtered_hashed_and_exported_through_outbox() {
    let setup = setup(436001, "export").await;
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/audit"))
        .respond_with(ResponseTemplate::new(204))
        .expect(2)
        .mount(&mock)
        .await;
    let sinks = vec![AuditSinkConfig::Webhook {
        name: "webhook".into(),
        url: format!("{}/audit", mock.uri()),
        bearer_token: Some("sink-secret".into()),
    }];
    let audit = AuditConfig {
        retention_seconds: sap_server::config::DEFAULT_AUDIT_RETENTION_SECONDS,
        sinks: sinks.clone(),
    };
    let (address, server) = serve(router(setup.store.clone(), &setup.root, audit)).await;
    let client = reqwest::Client::new();
    let base = format!("http://{address}");

    let created: Value = client
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(&setup.override_key)
        .json(&json!({
            "policy": {
                "compliance": {"level": "baa", "reason": "case-secret-patient-name"},
                "language": "en",
                "hints": ["secret hint text"],
                "speaker_ids": ["patient-speaker"]
            }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let session_id = created["id"].as_str().unwrap().to_owned();
    let checksum = sap_server::upload::sha256_hex(b"legacy-http-asr");

    let records: Value = client
        .get(format!(
            "{base}/v1/audit-records?session_id={session_id}&model=legacy-http-asr&checksum={checksum}&override=true&override_reason=case-secret-patient-name&purpose=asr"
        ))
        .bearer_auth(&setup.member_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let records = records["records"].as_array().unwrap();
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record["model_id"], "legacy-http-asr");
    assert_eq!(record["checksum"], checksum);
    assert_eq!(record["compliance"]["level"], "baa");
    assert_eq!(record["compliance"]["overridden"], true);
    assert!(
        record["compliance"]["override_reason_hash"]
            .as_str()
            .unwrap()
            .starts_with("hmac-sha256:")
    );
    assert!(
        record["parameters"]["hints"]
            .as_str()
            .unwrap()
            .starts_with("hmac-sha256:")
    );
    assert!(
        record["parameters"]["speaker_ids"]
            .as_str()
            .unwrap()
            .starts_with("hmac-sha256:")
    );
    assert_eq!(record["parameters"]["language"], "en");
    let serialized = serde_json::to_string(record).unwrap();
    for secret in [
        "secret hint text",
        "patient-speaker",
        "case-secret-patient-name",
    ] {
        assert!(!serialized.contains(secret), "audit leaked {secret}");
    }

    let recording: Value = client
        .post(format!("{base}/v1/recordings"))
        .bearer_auth(&setup.override_key)
        .json(&json!({
            "source": "upload",
            "expected_size_bytes": 1,
            "grant": {"user_ref": "patient-abc-123"}
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let recording_session = recording["session_id"].as_str().unwrap();
    let subject_records: Value = client
        .get(format!(
            "{base}/v1/audit-records?session_id={recording_session}"
        ))
        .bearer_auth(&setup.member_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let record = &subject_records["records"][0];
    assert!(
        record["subject_hash"]
            .as_str()
            .unwrap()
            .starts_with("hmac-sha256:")
    );
    assert!(
        !serde_json::to_string(record)
            .unwrap()
            .contains("patient-abc-123")
    );

    let verification = setup.store.verify_model_audit_chain().await.unwrap();
    assert!(verification.is_valid(), "{verification:?}");

    let delivered = sap_server::audit::dispatch_audit_outbox_once(&setup.store, &sinks)
        .await
        .unwrap();
    assert_eq!(delivered, 2);
    let pending: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_outbox WHERE status = 'pending'")
            .fetch_one(setup.store.pool())
            .await
            .unwrap();
    assert_eq!(pending, 0);

    server.abort();
    let _ = tokio::fs::remove_dir_all(setup.root).await;
}

#[tokio::test]
async fn session_does_not_start_when_audit_write_fails() {
    let base_url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let mut maintenance_url = url::Url::parse(&base_url).unwrap();
    maintenance_url.set_path("/postgres");
    let maintenance = sqlx::PgPool::connect(maintenance_url.as_str())
        .await
        .unwrap();
    let db_name = format!("sap_audit_fail_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {db_name}")))
        .execute(&maintenance)
        .await
        .unwrap();
    let mut test_url = url::Url::parse(&base_url).unwrap();
    test_url.set_path(&format!("/{db_name}"));
    let store = Store::connect(test_url.as_str()).await.unwrap();
    let tenant = TenantId::new();
    store.create_tenant(tenant, "audit-fail").await.unwrap();
    let app = AppId::new();
    store
        .create_app(app, tenant, "audit-fail-app")
        .await
        .unwrap();
    store.allow_destination(app, "local").await.unwrap();
    let key = app_key(
        &store,
        app,
        &[
            "live:use".to_owned(),
            "jobs:read".to_owned(),
            "audio:write".to_owned(),
        ],
    )
    .await;
    sqlx::query(
        "CREATE FUNCTION fail_audit_insert() RETURNS trigger LANGUAGE plpgsql AS $$ \
         BEGIN RAISE EXCEPTION 'audit write failed'; END; $$",
    )
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER fail_audit_insert BEFORE INSERT ON model_audit_records \
         FOR EACH ROW EXECUTE FUNCTION fail_audit_insert()",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let root = std::env::temp_dir().join(format!("sap-audit-fail-{}", uuid::Uuid::new_v4()));
    let compliance = RuntimeCompliance {
        settings: DeploymentCompliance {
            default_level: ComplianceLevel::Open,
            loosest_level: ComplianceLevel::Open,
            require_override_reason: false,
        },
        ..RuntimeCompliance::default()
    };
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let app_router = api::router(api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        store: store.clone(),
        auth: AuthService::new(store.clone(), AuthMode::Required),
        audio_stores: AudioStoreRegistry::new("local", stores).unwrap(),
        embedder: None,
        live_transcriber: None,
        pipeline: None,
        tts: None,
        agent: None,
        acoustic_wake: None,
        models: None,
        compliance,
        scheduling: Default::default(),
        audit: AuditConfig::default(),
        settings: Default::default(),
        email: None,
        shutdown: Default::default(),
        cluster: None,
        speaker_sources: Default::default(),
    });
    let (address, server) = serve(app_router).await;
    let client = reqwest::Client::new();
    let response = client
        .post(format!("http://{address}/v1/sessions"))
        .bearer_auth(&key)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 500);
    let idempotent = client
        .post(format!("http://{address}/v1/sessions"))
        .bearer_auth(&key)
        .header("Idempotency-Key", "audit-fail-key")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(idempotent.status(), 500);
    let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions WHERE app_id = $1")
        .bind(app.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(
        sessions, 0,
        "failed audit write must not leave a started session"
    );

    let owner = sap_domain::ResourceOwner {
        tenant_id: tenant,
        app_id: app,
    };
    let session_id = store
        .create_session(owner, "local", DraftMode::Server, "audio/wav", json!({}))
        .await
        .unwrap();
    let audio_id = AudioObjectId::new();
    store
        .create_audio_linked(
            owner,
            &AudioObject {
                id: audio_id,
                destination: "local".into(),
                object_key: format!("linked-{audio_id}"),
                media_type: "audio/wav".into(),
                size_bytes: 5,
            },
            session_id,
        )
        .await
        .unwrap();
    let job = client
        .post(format!("http://{address}/v1/jobs"))
        .bearer_auth(&key)
        .json(&json!({"audio_id": audio_id}))
        .send()
        .await
        .unwrap();
    assert_eq!(job.status(), 500);
    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs WHERE app_id = $1")
        .bind(app.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(jobs, 0, "failed audit write must not leave a job");
    let session_status: (String, Option<uuid::Uuid>) =
        sqlx::query_as("SELECT status, final_job_id FROM sessions WHERE id = $1")
            .bind(session_id.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(session_status.0, "open");
    assert!(session_status.1.is_none());
    let session_jobs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM session_jobs WHERE app_id = $1")
            .bind(app.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(session_jobs, 0);
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM webhook_events WHERE app_id = $1")
        .bind(app.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(events, 0, "failed audit write must roll back job.created");
    let work_items: i64 = sqlx::query_scalar("SELECT count(*) FROM work_items WHERE app_id = $1")
        .bind(app.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(work_items, 0);
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
    drop(store);
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE {db_name} WITH (FORCE)"
    )))
    .execute(&maintenance)
    .await
    .unwrap();
}
