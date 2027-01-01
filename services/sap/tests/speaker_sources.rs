use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{ApiKeyId, AppId, ResourceOwner, TenantId};
use sap_processing::{
    AudioInput, ComplianceDeclaration, ComplianceLevel, ComplianceRequirements, Embedder,
    TranscribeError,
};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, all_scopes, generate_api_key, hash_credential};
use sap_server::speaker_sources::{
    ExternalApiSource, ExternalPostgresSource, SpeakerSource, SpeakerSourceRegistry,
};
use sap_store::Store;
use serde_json::{Value, json};

struct FixedEmbedder;

#[async_trait]
impl Embedder for FixedEmbedder {
    async fn embed(&self, _audio: AudioInput<'_>) -> Result<Vec<f32>, TranscribeError> {
        Ok(vec![1.0, 0.0])
    }
}

async fn app_key(store: &Store, app_id: AppId, role: &str, scopes: &[String]) -> String {
    let principal = store.app_principal(app_id).await.unwrap().unwrap();
    let secret = generate_api_key("sapk_");
    store
        .create_api_key(
            ApiKeyId::new(),
            principal,
            &hash_credential(&secret),
            role,
            scopes,
            None,
        )
        .await
        .unwrap();
    secret
}

#[tokio::test]
async fn named_sources_are_validated_at_request_time_and_credentials_stay_out_of_policies() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424253)")
        .execute(&mut *db_lock)
        .await
        .unwrap();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tenant = TenantId::new();
    store
        .create_tenant(tenant, &format!("source-tenant-{suffix}"))
        .await
        .unwrap();
    let app = AppId::new();
    store
        .create_app(app, tenant, &format!("source-app-{suffix}"))
        .await
        .unwrap();
    store.allow_destination(app, "local").await.unwrap();
    let sysadmin = sap_server::admin::bootstrap_sysadmin(&store).await.unwrap();
    let scopes: Vec<String> = all_scopes().into_iter().collect();
    let member_key = app_key(&store, app, "member", &scopes).await;

    let api_source = ExternalApiSource::new(
        "directory",
        "https://snippets.example.com",
        &[],
        Some("api-secret-token".into()),
        7200,
        None,
        ComplianceDeclaration::default(),
    )
    .unwrap();
    let pg_source = ExternalPostgresSource::new(
        "hr",
        "postgres://hr:pg-secret@db.example.com/hr",
        "speaker_snippets",
        "user_id",
        "audio",
        ComplianceDeclaration::default(),
    )
    .unwrap();
    let registry = SpeakerSourceRegistry::new(HashMap::from([
        (
            "directory".to_owned(),
            Arc::new(api_source) as Arc<dyn SpeakerSource>,
        ),
        (
            "hr".to_owned(),
            Arc::new(pg_source) as Arc<dyn SpeakerSource>,
        ),
    ]));
    let root = std::env::temp_dir().join(format!("sap-source-api-{suffix}"));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let app_router = api::router(api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        shutdown: Default::default(),
        store: store.clone(),
        auth: AuthService::new(store.clone(), AuthMode::Required),
        audio_stores: AudioStoreRegistry::new("local", stores).unwrap(),
        speaker_sources: registry,
        embedder: None,
        live_transcriber: None,
        pipeline: None,
        cluster: None,
        tts: None,
        agent: None,
        acoustic_wake: None,
        models: None,
        compliance: Default::default(),
        scheduling: Default::default(),
        audit: Default::default(),
        settings: Default::default(),
        email: None,
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app_router).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{address}");

    let allowed = client
        .post(format!("{base}/v1/admin/apps/{app}/speaker-sources"))
        .bearer_auth(&sysadmin)
        .json(&json!({"name": "directory"}))
        .send()
        .await
        .unwrap();
    assert_eq!(allowed.status(), reqwest::StatusCode::OK);

    let created: Value = client
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(&member_key)
        .json(&json!({
            "policy": {
                "speaker_source": {
                    "source": "directory",
                    "user_ids": ["u1", "u2"]
                }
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
    let session_id = created["id"].as_str().unwrap();
    let session: Value = client
        .get(format!("{base}/v1/sessions/{session_id}"))
        .bearer_auth(&member_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let session_text = session.to_string();
    assert_eq!(session["policy"]["speaker_source"]["name"], "directory");
    assert_eq!(
        session["policy"]["speaker_source"]["user_ids"],
        json!(["u1", "u2"])
    );
    assert!(!session_text.contains("api-secret-token"), "{session_text}");
    assert!(
        !session_text.contains("snippets.example.com"),
        "{session_text}"
    );
    assert!(!session_text.contains("speaker_snippets"), "{session_text}");

    let unknown = client
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(&member_key)
        .json(&json!({
            "policy": {"speaker_source": {"name": "missing", "user_ids": ["u1"]}}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), reqwest::StatusCode::BAD_REQUEST);

    let unauthorized = client
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(&member_key)
        .json(&json!({
            "policy": {"speaker_source": {"name": "hr", "user_ids": ["u1"]}}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), reqwest::StatusCode::FORBIDDEN);

    let non_compliant = client
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(&member_key)
        .json(&json!({
            "policy": {
                "compliance": {"level": "private"},
                "speaker_source": {"name": "directory", "user_ids": ["u1"]}
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(non_compliant.status(), reqwest::StatusCode::BAD_REQUEST);
    assert!(
        non_compliant
            .text()
            .await
            .unwrap()
            .contains("compliance policy"),
        "compliance rejection should explain the policy mismatch"
    );

    for payload in [
        json!({"name": "directory", "user_ids": ["u1"], "api_base_url": "https://evil.example"}),
        json!({"name": "directory", "user_ids": ["u1"], "postgres_url": "postgres://evil"}),
        json!({"name": "directory", "user_ids": ["u1"], "table_name": "users"}),
        json!({"type": "external_api", "user_ids": ["u1"]}),
    ] {
        let rejected = client
            .post(format!("{base}/v1/sessions"))
            .bearer_auth(&member_key)
            .json(&json!({"policy": {"speaker_source": payload}}))
            .send()
            .await
            .unwrap();
        assert_eq!(rejected.status(), reqwest::StatusCode::BAD_REQUEST);
    }

    let too_many: Vec<String> = (0..101).map(|index| format!("u{index}")).collect();
    let too_many = client
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(&member_key)
        .json(&json!({
            "policy": {"speaker_source": {"name": "directory", "user_ids": too_many}}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(too_many.status(), reqwest::StatusCode::BAD_REQUEST);

    let stored_too_many: Vec<String> = (0..101).map(|index| format!("s{index}")).collect();
    let stored_too_many = client
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(&member_key)
        .json(&json!({"policy": {"speaker_ids": stored_too_many}}))
        .send()
        .await
        .unwrap();
    assert_eq!(stored_too_many.status(), reqwest::StatusCode::BAD_REQUEST);

    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn external_postgres_source_reads_bound_snippets_and_reports_skips() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424254)")
        .execute(&mut *db_lock)
        .await
        .unwrap();
    let table = "issue53_external_snippets";
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TABLE IF NOT EXISTS \"{table}\" (user_id text PRIMARY KEY, audio bytea NOT NULL)"
    )))
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM \"{table}\"")))
        .execute(store.pool())
        .await
        .unwrap();
    let wav = sap_processing::pcm16k_to_wav(&vec![0_i16; 1600]).unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO \"{table}\" (user_id, audio) VALUES ($1, $2), ($3, $4)"
    )))
    .bind("u1")
    .bind(&wav)
    .bind("bad")
    .bind(b"not audio".to_vec())
    .execute(store.pool())
    .await
    .unwrap();

    let source = ExternalPostgresSource::new(
        "hr",
        &url,
        table,
        "user_id",
        "audio",
        ComplianceDeclaration::default(),
    )
    .unwrap();
    let owner = ResourceOwner {
        tenant_id: TenantId(uuid::Uuid::from_u128(1)),
        app_id: AppId(uuid::Uuid::from_u128(2)),
    };
    let ids = vec![
        "u1".to_owned(),
        "missing".to_owned(),
        "bad".to_owned(),
        "x'; DROP TABLE issue53_external_snippets; --".to_owned(),
    ];
    let resolution = source
        .resolve(
            owner,
            &ids,
            &FixedEmbedder,
            ComplianceRequirements::for_level(ComplianceLevel::Open),
        )
        .await
        .unwrap();
    assert_eq!(resolution.candidates.len(), 1);
    assert_eq!(resolution.candidates[0].external_id, "u1");
    assert_eq!(
        resolution.skipped_speaker_ids,
        vec![
            "missing",
            "bad",
            "x'; DROP TABLE issue53_external_snippets; --"
        ]
    );
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM information_schema.tables \
         WHERE table_schema = 'public' AND table_name = $1)",
    )
    .bind(table)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(exists);
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP TABLE \"{table}\"")))
        .execute(store.pool())
        .await
        .unwrap();
}
