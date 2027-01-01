use std::collections::HashMap;
use std::sync::Arc;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{ApiKeyId, AppId, TenantId};
use sap_processing::{ComplianceLevel, DeploymentCompliance, ModelCompliance};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, all_scopes, generate_api_key, hash_credential};
use sap_server::compliance::RuntimeCompliance;
use sap_store::Store;
use serde_json::{Value, json};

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

async fn setup(
    lock: i64,
) -> (
    tokio::sync::MutexGuard<'static, ()>,
    Store,
    sqlx::pool::PoolConnection<sqlx::Postgres>,
    AppId,
    String,
    String,
    std::path::PathBuf,
) {
    static TEST_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    let guard = TEST_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await;
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(lock)
        .execute(&mut *db_lock)
        .await
        .unwrap();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tenant = TenantId::new();
    store
        .create_tenant(tenant, &format!("compliance-tenant-{suffix}"))
        .await
        .unwrap();
    let app = AppId::new();
    store
        .create_app(app, tenant, &format!("compliance-app-{suffix}"))
        .await
        .unwrap();
    store.allow_destination(app, "local").await.unwrap();
    let member_key = app_key(
        &store,
        app,
        &["live:use".to_owned(), "jobs:read".to_owned()],
    )
    .await;
    let override_key = app_key(&store, app, &all_scopes().into_iter().collect::<Vec<_>>()).await;
    let root = std::env::temp_dir().join(format!("sap-compliance-api-{suffix}"));
    (guard, store, db_lock, app, member_key, override_key, root)
}

fn router(store: Store, root: &std::path::Path, compliance: RuntimeCompliance) -> axum::Router {
    let local = Arc::new(LocalAudioStore::new(root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    api::router(api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        store: store.clone(),
        auth: AuthService::new(store, AuthMode::Required),
        audio_stores: AudioStoreRegistry::new("local", stores).unwrap(),
        speaker_sources: Default::default(),
        embedder: None,
        live_transcriber: None,
        pipeline: None,
        cluster: None,
        tts: None,
        agent: None,
        acoustic_wake: None,
        models: None,
        compliance,
        scheduling: Default::default(),
        audit: Default::default(),
        settings: Default::default(),
        email: None,
        shutdown: Default::default(),
    })
}

async fn serve(router: axum::Router) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (address, server)
}

#[tokio::test]
async fn session_compliance_tightens_freely_and_loosens_with_permission_and_reason() {
    let (_guard, store, _db_lock, _app, member_key, override_key, root) = setup(424250).await;
    let compliance = RuntimeCompliance {
        settings: DeploymentCompliance {
            default_level: ComplianceLevel::Private,
            loosest_level: ComplianceLevel::Baa,
            require_override_reason: true,
        },
        ..RuntimeCompliance::default()
    };
    let (address, server) = serve(router(store.clone(), &root, compliance)).await;
    let client = reqwest::Client::new();
    let base = format!("http://{address}");

    let default_session: Value = client
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(&member_key)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let default_id = default_session["id"].as_str().unwrap();
    let fetched: Value = client
        .get(format!("{base}/v1/sessions/{default_id}"))
        .bearer_auth(&member_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fetched["policy"]["compliance"]["level"], "private");
    assert_eq!(fetched["policy"]["compliance"]["zero_retention"], true);
    assert_eq!(
        fetched["policy"]["compliance"]["allow_foreign_residency"],
        false
    );

    let tightened: Value = client
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(&member_key)
        .json(&json!({"policy": {"compliance": {"level": "local"}}}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let tightened_id = tightened["id"].as_str().unwrap();
    let tightened_get: Value = client
        .get(format!("{base}/v1/sessions/{tightened_id}"))
        .bearer_auth(&member_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tightened_get["policy"]["compliance"]["level"], "local");
    assert_eq!(tightened_get["policy"]["compliance"]["overridden"], false);

    let forbidden = client
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(&member_key)
        .json(&json!({
            "policy": {"compliance": {"level": "baa", "reason": "contract"}}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden.status(), 403);

    let missing_reason = client
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(&override_key)
        .json(&json!({
            "policy": {"compliance": {"level": "baa"}}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_reason.status(), 400);
    assert!(
        missing_reason.text().await.unwrap().contains("reason"),
        "missing reason error should explain the requirement"
    );

    let beyond_ceiling = client
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(&override_key)
        .json(&json!({
            "policy": {"compliance": {"level": "open", "reason": "too far"}}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(beyond_ceiling.status(), 400);

    let loosened: Value = client
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(&override_key)
        .json(&json!({
            "policy": {"compliance": {"level": "baa", "reason": "support case 123"}}
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let loosened_id = loosened["id"].as_str().unwrap();
    let loosened_get: Value = client
        .get(format!("{base}/v1/sessions/{loosened_id}"))
        .bearer_auth(&member_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(loosened_get["policy"]["compliance"]["level"], "baa");
    assert_eq!(loosened_get["policy"]["compliance"]["overridden"], true);
    assert_eq!(
        loosened_get["policy"]["compliance"]["reason"],
        "support case 123"
    );

    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn session_with_no_permitted_backend_fails_to_start() {
    let (_guard, store, _db_lock, _app, member_key, _override_key, root) = setup(424251).await;
    let compliance = RuntimeCompliance {
        settings: DeploymentCompliance {
            default_level: ComplianceLevel::Private,
            loosest_level: ComplianceLevel::Baa,
            require_override_reason: false,
        },
        legacy_asr: Some(ModelCompliance {
            level: ComplianceLevel::Open,
            zero_retention: false,
            foreign_residency: true,
        }),
        ..RuntimeCompliance::default()
    };
    let (address, server) = serve(router(store.clone(), &root, compliance)).await;
    let client = reqwest::Client::new();
    let base = format!("http://{address}");

    let failed = client
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(&member_key)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(failed.status(), 503);
    let body = failed.text().await.unwrap();
    assert!(
        body.contains("compliance level") || body.contains("transcription"),
        "expected compliance error, got {body}"
    );

    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}
