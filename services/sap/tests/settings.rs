use std::collections::HashMap;
use std::sync::Arc;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{AppId, ResourceOwner, TenantId};
use sap_processing::{
    CompliancePolicy, DeploymentCompliance, ModelManifest, ModelRegistry, PipelineSpec,
    S3WeightConfig, ValidatedPipeline,
};
use sap_server::api::{self, AppState};
use sap_server::auth::{AuthMode, AuthService};
use sap_server::compliance::RuntimeCompliance;
use sap_server::config::{AuditConfig, ModelPipelineConfig};
use sap_server::model_pipeline::ModelPipelineRuntime;
use sap_server::settings::{
    PROPAGATION_BOUND_SECONDS, PROPAGATION_POLL_SECONDS, SettingsRuntime, base_document_from_state,
    refresh_once,
};
use sap_store::Store;
use serde_json::{Value, json};

struct TestServer {
    store: Store,
    client: reqwest::Client,
    base: String,
    root: std::path::PathBuf,
    server: tokio::task::JoinHandle<()>,
    _lock: sqlx::pool::PoolConnection<sqlx::Postgres>,
}

struct TestConfig {
    locked: Vec<&'static str>,
    node_id: &'static str,
    compliance: DeploymentCompliance,
    audit_retention_seconds: u64,
}

impl Default for TestConfig {
    fn default() -> Self {
        Self {
            locked: Vec::new(),
            node_id: "api-test-node",
            compliance: DeploymentCompliance {
                default_level: sap_processing::ComplianceLevel::Private,
                loosest_level: sap_processing::ComplianceLevel::Baa,
                require_override_reason: true,
            },
            audit_retention_seconds: 6 * 365 * 24 * 60 * 60,
        }
    }
}

fn state_with(
    store: &Store,
    root: &std::path::Path,
    compliance: DeploymentCompliance,
    audit_retention_seconds: u64,
    pipeline: Option<Arc<ModelPipelineRuntime>>,
) -> AppState {
    let local = Arc::new(LocalAudioStore::new(root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    AppState {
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
        pipeline,
        tts: None,
        agent: None,
        acoustic_wake: None,
        models: None,
        compliance: RuntimeCompliance {
            settings: compliance,
            ..RuntimeCompliance::default()
        },
        audit: AuditConfig {
            retention_seconds: audit_retention_seconds,
            sinks: Vec::new(),
        },
        settings: Default::default(),
        email: None,
        scheduling: Default::default(),
    }
}

const DEFAULT_LIMITS: &[(&str, i64)] = &[
    ("concurrent_jobs", 64),
    ("concurrent_live_sessions", 64),
    ("uploaded_bytes_month", 107_374_182_400),
    ("processed_audio_seconds_month", 1_000_000),
    ("llm_tokens_month", 100_000_000),
    ("tts_characters_month", 100_000_000),
    ("stored_bytes", 214_748_364_800),
    ("ws_connections", 256),
    ("requests_per_minute", 6000),
];

async fn reset_default_limits(store: &Store) {
    sqlx::query("DELETE FROM tenant_default_limits")
        .execute(store.pool())
        .await
        .unwrap();
    for (dimension, value) in DEFAULT_LIMITS {
        sqlx::query("INSERT INTO tenant_default_limits (dimension, limit_value) VALUES ($1, $2)")
            .bind(dimension)
            .bind(value)
            .execute(store.pool())
            .await
            .unwrap();
    }
}

async fn setup(lock_id: i64, config: TestConfig) -> TestServer {
    setup_with_pipeline(lock_id, config, None).await
}

async fn setup_with_pipeline(
    lock_id: i64,
    config: TestConfig,
    pipeline_config: Option<ModelPipelineConfig>,
) -> TestServer {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    let _ = lock_id;
    sqlx::query("SELECT pg_advisory_lock(424280)")
        .execute(&mut *db_lock)
        .await
        .unwrap();
    sqlx::query(
        "TRUNCATE settings_versions, settings_node_status, settings_node_alerts, \
                  model_evaluation_gates RESTART IDENTITY CASCADE",
    )
    .execute(&mut *db_lock)
    .await
    .unwrap();
    reset_default_limits(&store).await;
    let root = std::env::temp_dir().join(format!("sap-settings-test-{}", uuid::Uuid::new_v4()));
    let pipeline = match pipeline_config {
        Some(config) => Some(Arc::new(
            ModelPipelineRuntime::load_managed(
                config,
                None,
                sap_processing::DeploymentCompliance::default(),
            )
            .await
            .unwrap(),
        )),
        None => None,
    };
    let mut state = state_with(
        &store,
        &root,
        config.compliance,
        config.audit_retention_seconds,
        pipeline.clone(),
    );
    let base = base_document_from_state(&state).await;
    let runtime = SettingsRuntime::new(
        config.node_id,
        "api+worker",
        base,
        config.locked.into_iter().map(str::to_owned).collect(),
        pipeline,
    );
    state.settings = runtime;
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

    async fn create_credential(&self, admin: &str, scopes: &[&str]) -> String {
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
        created["key"].as_str().unwrap().to_owned()
    }

    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        key: &str,
        body: Option<Value>,
    ) -> reqwest::Response {
        let mut request = self
            .client
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(key);
        if let Some(body) = body {
            request = request.json(&body);
        }
        request.send().await.unwrap()
    }

    async fn json(
        &self,
        method: reqwest::Method,
        path: &str,
        key: &str,
        body: Option<Value>,
    ) -> Value {
        let response = self.request(method, path, key, body).await;
        let status = response.status();
        let text = response.text().await.unwrap();
        assert!(status.is_success(), "request failed with {status}: {text}");
        serde_json::from_str(&text).unwrap_or(Value::Null)
    }

    async fn cleanup(self) {
        reset_default_limits(&self.store).await;
        self.server.abort();
        let _ = tokio::fs::remove_dir_all(self.root).await;
    }
}

fn manifest_toml(id: &str, version: &str, checksum: &str, commercial_use: &str) -> String {
    format!(
        r#"
schema = 1
id = "{id}"
version = "{version}"
backend = "sidecar"
protocol = "onnx_asr"

[capabilities]
stages = ["asr"]

[license]
spdx = "Apache-2.0"
commercial_use = "{commercial_use}"

[compliance]
level = "private"
zero_retention = true
foreign_residency = false

[weights]
uri = "s3://models/{id}/{version}/model.bin"
sha256 = "{checksum}"
"#
    )
}

async fn managed_pipeline_config(
    ids: &[(&str, &str)],
) -> (ModelPipelineConfig, std::path::PathBuf) {
    let root = std::env::temp_dir().join(format!("sap-settings-pipeline-{}", uuid::Uuid::new_v4()));
    let manifest_dir = root.join("manifests");
    std::fs::create_dir_all(&manifest_dir).unwrap();
    let mut first_id = None;
    for (index, (id, commercial_use)) in ids.iter().enumerate() {
        let path = manifest_dir.join(format!("{id}.toml"));
        std::fs::write(
            &path,
            manifest_toml(id, "1.0.0", &format!("{:064}", index + 1), commercial_use),
        )
        .unwrap();
        if first_id.is_none() {
            first_id = Some(*id);
        }
    }
    let paths: Vec<_> = std::fs::read_dir(&manifest_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    let registry = ModelRegistry::load_paths(&paths, CompliancePolicy::default()).unwrap();
    let first = first_id.unwrap();
    let spec: PipelineSpec = toml::from_str(&format!(
        "asr = [{{ model = \"{first}\", url = \"http://127.0.0.1:9000\" }}]"
    ))
    .unwrap();
    let pipeline = ValidatedPipeline::from_spec(
        &spec,
        &registry,
        &sap_processing::BackendRegistry::with_sidecar(),
    )
    .unwrap();
    let config = ModelPipelineConfig {
        manifests: paths,
        cache_dir: root.join("cache"),
        compliance: CompliancePolicy::default(),
        spec,
        pipeline,
        s3: S3WeightConfig {
            endpoint: "http://127.0.0.1:9000".into(),
            bucket: "models".into(),
            region: "us-east-1".into(),
            access_key_id: "key".into(),
            secret_access_key: "secret".into(),
            session_token: None,
        },
        window_ms: 30_000,
        confidence: Default::default(),
        speech_second_check: Default::default(),
        filter_invented_text: true,
        asr_batch: Default::default(),
        gpu_worker: Default::default(),
        worker_role: false,
    };
    (config, root)
}

#[tokio::test]
async fn settings_preview_save_history_restore_export_and_conflict() {
    let test = setup(424280, TestConfig::default()).await;
    let admin = test.admin_key().await;
    let settings_key = test.create_credential(&admin, &["settings"]).await;

    let current = test
        .json(
            reqwest::Method::GET,
            "/v1/admin/settings",
            &settings_key,
            None,
        )
        .await;
    let start_version = current["version"].as_i64().unwrap();
    assert!(current["settings"]["worker.qa_flag_threshold"].is_number());
    assert_eq!(current["locked"], json!([]));

    let preview = test
        .json(
            reqwest::Method::POST,
            "/v1/admin/settings/preview",
            &settings_key,
            Some(json!({
                "settings": {
                    "worker.qa_flag_threshold": 0.55,
                    "worker.asr_window_ms": 20000,
                    "worker.concurrency": 2,
                    "worker.rolling_correction_concurrency": 2,
                    "retention.seconds": 3600,
                    "compliance.default_level": "private",
                    "compliance.loosest_level": "baa",
                    "tenants.default_limits": {"concurrent_jobs": 8}
                }
            })),
        )
        .await;
    assert_eq!(preview["valid"], true, "{preview}");
    assert!(
        preview["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|change| change["key"] == "worker.qa_flag_threshold")
    );

    let invalid = test
        .json(
            reqwest::Method::POST,
            "/v1/admin/settings/preview",
            &settings_key,
            Some(json!({"settings": {"worker.qa_flag_threshold": 1.5}})),
        )
        .await;
    assert_eq!(invalid["valid"], false);
    assert!(
        invalid["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|error| error.as_str().unwrap().contains("qa_flag_threshold"))
    );

    for secret in [
        json!({"settings": {"database.url": "postgres://secret"}}),
        json!({"settings": {"auth_mode": "disabled"}}),
        json!({"settings": {"cluster.secret": "join"}}),
        json!({"settings": {"smtp.password": "pw"}}),
    ] {
        let response = test
            .request(
                reqwest::Method::POST,
                "/v1/admin/settings",
                &settings_key,
                Some(json!({
                    "expected_version": start_version,
                    "reason": "must fail",
                    "settings": secret["settings"]
                })),
            )
            .await;
        assert_eq!(response.status(), 400);
        let body = response.text().await.unwrap();
        assert!(
            body.contains("secret") || body.contains("unknown setting"),
            "{body}"
        );
    }

    let first = test
        .json(
            reqwest::Method::POST,
            "/v1/admin/settings",
            &settings_key,
            Some(json!({
                "expected_version": start_version,
                "reason": "tune review threshold",
                "settings": {
                    "worker.qa_flag_threshold": 0.55,
                    "worker.asr_window_ms": 20000,
                    "worker.concurrency": 2,
                    "worker.rolling_correction_concurrency": 2,
                    "retention.seconds": 3600,
                    "tenants.default_limits": {"concurrent_jobs": 8}
                }
            })),
        )
        .await;
    assert_eq!(first["applied"], true, "{first}");
    let first_version = first["version"].as_i64().unwrap();
    assert_eq!(first_version, start_version + 1);

    // Stale expected version conflicts instead of overwriting.
    let conflict = test
        .request(
            reqwest::Method::POST,
            "/v1/admin/settings",
            &settings_key,
            Some(json!({
                "expected_version": start_version,
                "reason": "stale edit",
                "settings": {"worker.qa_flag_threshold": 0.6}
            })),
        )
        .await;
    assert_eq!(conflict.status(), 409);

    let second = test
        .json(
            reqwest::Method::POST,
            "/v1/admin/settings",
            &settings_key,
            Some(json!({
                "expected_version": first_version,
                "reason": "tune threshold again",
                "settings": {"worker.qa_flag_threshold": 0.65}
            })),
        )
        .await;
    let second_version = second["version"].as_i64().unwrap();

    let history = test
        .json(
            reqwest::Method::GET,
            "/v1/admin/settings/history?limit=20",
            &settings_key,
            None,
        )
        .await;
    let versions = history["versions"].as_array().unwrap();
    let saved = versions
        .iter()
        .find(|version| version["version"] == first_version)
        .unwrap();
    assert_eq!(saved["reason"], "tune review threshold");
    assert!(saved["author"].as_str().unwrap().contains("key:"));
    assert_eq!(saved["before"]["worker.qa_flag_threshold"], 0.7);
    assert_eq!(saved["after"]["worker.qa_flag_threshold"], 0.55);
    assert_eq!(saved["validation"]["valid"], true);

    let restored = test
        .json(
            reqwest::Method::POST,
            &format!("/v1/admin/settings/restore/{first_version}"),
            &settings_key,
            Some(json!({
                "expected_version": second_version,
                "reason": "restore earlier threshold"
            })),
        )
        .await;
    assert_eq!(restored["applied"], true, "{restored}");
    assert_eq!(restored["settings"]["worker.qa_flag_threshold"], 0.55);
    let restored_version = restored["version"].as_i64().unwrap();
    let restored_record = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/admin/settings/history/{restored_version}"),
            &settings_key,
            None,
        )
        .await;
    assert_eq!(restored_record["restored_from"], first_version);

    let exported = test
        .json(
            reqwest::Method::GET,
            "/v1/admin/settings/export",
            &settings_key,
            None,
        )
        .await;
    let toml = exported["toml"].as_str().unwrap();
    assert!(toml.contains("qa_flag_threshold = 0.55"), "{toml}");
    assert!(toml.contains("[worker]"), "{toml}");
    assert!(!toml.contains("postgres://"));
    assert!(!toml.contains("secret"));
    assert_eq!(exported["version"], restored_version);

    let raw = reqwest::get(format!("{}/health", test.base)).await.unwrap();
    assert_eq!(
        raw.headers()
            .get("x-sap-settings-version")
            .unwrap()
            .to_str()
            .unwrap(),
        restored_version.to_string()
    );

    test.cleanup().await;
}

#[tokio::test]
async fn locked_settings_are_read_only() {
    let test = setup(
        424281,
        TestConfig {
            locked: vec!["worker.qa_flag_threshold", "compliance"],
            ..TestConfig::default()
        },
    )
    .await;
    let admin = test.admin_key().await;
    let settings_key = test.create_credential(&admin, &["settings"]).await;
    let full_key = test.create_credential(&admin, &["full"]).await;
    let current = test
        .json(
            reqwest::Method::GET,
            "/v1/admin/settings",
            &settings_key,
            None,
        )
        .await;
    assert_eq!(
        current["locked"],
        json!(["worker.qa_flag_threshold", "compliance"])
    );
    let version = current["version"].as_i64().unwrap();

    for key in [&settings_key, &full_key] {
        let response = test
            .request(
                reqwest::Method::POST,
                "/v1/admin/settings",
                key,
                Some(json!({
                    "expected_version": version,
                    "reason": "attempt locked change",
                    "settings": {
                        "worker.qa_flag_threshold": 0.2,
                        "compliance.default_level": "baa"
                    }
                })),
            )
            .await;
        assert_eq!(response.status(), 409);
    }
    let preview = test
        .json(
            reqwest::Method::POST,
            "/v1/admin/settings/preview",
            &settings_key,
            Some(json!({"settings": {"compliance.default_level": "baa"}})),
        )
        .await;
    assert_eq!(preview["valid"], false);
    assert!(
        preview["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|error| error.as_str().unwrap().contains("locked"))
    );
    // Unlocked settings still change while locked keys stay at file values.
    let saved = test
        .json(
            reqwest::Method::POST,
            "/v1/admin/settings",
            &settings_key,
            Some(json!({
                "expected_version": version,
                "reason": "change unlocked threshold",
                "settings": {"retention.seconds": 120}
            })),
        )
        .await;
    assert_eq!(saved["settings"]["worker.qa_flag_threshold"], 0.7);
    assert_eq!(saved["settings"]["retention.seconds"], 120);
    test.cleanup().await;
}

#[tokio::test]
async fn dangerous_changes_require_full_permission_and_reason() {
    let test = setup(424282, TestConfig::default()).await;
    let admin = test.admin_key().await;
    let settings_key = test.create_credential(&admin, &["settings"]).await;
    let full_key = test.create_credential(&admin, &["full"]).await;
    let current = test
        .json(
            reqwest::Method::GET,
            "/v1/admin/settings",
            &settings_key,
            None,
        )
        .await;
    let version = current["version"].as_i64().unwrap();

    // Normal settings changes work with the settings scope.
    let normal = test
        .json(
            reqwest::Method::POST,
            "/v1/admin/settings",
            &settings_key,
            Some(json!({
                "expected_version": version,
                "reason": "lower content retention",
                "settings": {"retention.seconds": 3600}
            })),
        )
        .await;
    let version = normal["version"].as_i64().unwrap();

    for dangerous in [
        json!({
            "compliance.default_level": "baa"
        }),
        json!({"audit.retention_seconds": 3600}),
    ] {
        let response = test
            .request(
                reqwest::Method::POST,
                "/v1/admin/settings",
                &settings_key,
                Some(json!({
                    "expected_version": version,
                    "reason": "too dangerous for settings",
                    "settings": dangerous
                })),
            )
            .await;
        assert_eq!(response.status(), 403);
    }
    let missing_reason = test
        .request(
            reqwest::Method::POST,
            "/v1/admin/settings",
            &full_key,
            Some(json!({
                "expected_version": version,
                "reason": " ",
                "settings": {"audit.retention_seconds": 3600}
            })),
        )
        .await;
    assert_eq!(missing_reason.status(), 400);
    let allowed = test
        .json(
            reqwest::Method::POST,
            "/v1/admin/settings",
            &full_key,
            Some(json!({
                "expected_version": version,
                "reason": "approved legal hold change",
                "settings": {"compliance.default_level": "baa", "audit.retention_seconds": 3600}
            })),
        )
        .await;
    assert_eq!(allowed["settings"]["compliance.default_level"], "baa");
    assert_eq!(allowed["settings"]["audit.retention_seconds"], 3600);

    // A settings credential cannot create a full credential to escalate.
    let escalation = test
        .request(
            reqwest::Method::POST,
            "/v1/admin/credentials",
            &settings_key,
            Some(json!({"scopes": ["full"]})),
        )
        .await;
    assert_eq!(escalation.status(), 403);
    test.cleanup().await;
}

#[tokio::test]
async fn propagation_reports_version_and_failed_node_keeps_last_good_with_alert() {
    const {
        assert!(PROPAGATION_POLL_SECONDS <= PROPAGATION_BOUND_SECONDS);
        assert!(PROPAGATION_BOUND_SECONDS <= 10);
    }
    let test = setup(
        424283,
        TestConfig {
            node_id: "node-a",
            ..TestConfig::default()
        },
    )
    .await;
    let admin = test.admin_key().await;
    let settings_key = test.create_credential(&admin, &["settings"]).await;
    let current = test
        .json(
            reqwest::Method::GET,
            "/v1/admin/settings",
            &settings_key,
            None,
        )
        .await;
    let version = current["version"].as_i64().unwrap();
    let base = current["settings"].clone();
    // Node B has the same TOML base but locks the key the new version changes.
    let node_b = SettingsRuntime::new(
        "node-b",
        "worker",
        base.clone(),
        vec!["worker.qa_flag_threshold".into()],
        None,
    );
    let node_c = SettingsRuntime::new("node-c", "api", base, Vec::new(), None);

    let saved = test
        .json(
            reqwest::Method::POST,
            "/v1/admin/settings",
            &settings_key,
            Some(json!({
                "expected_version": version,
                "reason": "raise threshold",
                "settings": {"worker.qa_flag_threshold": 0.8}
            })),
        )
        .await;
    let new_version = saved["version"].as_i64().unwrap();
    assert_eq!(saved["applied"], true);

    // Node C picks up the version on its next poll.
    refresh_once(&test.store, &node_c).await.unwrap();
    assert_eq!(node_c.applied_version().await, new_version);

    // Node B has a file lock for the changed key, so its file value wins on apply.
    refresh_once(&test.store, &node_b).await.unwrap();
    assert_eq!(node_b.applied_version().await, new_version);
    assert_eq!(node_b.qa_flag_threshold(0.7).await, 0.7);

    // A node that cannot validate a stored version keeps its last good version and alerts.
    let latest = test.store.latest_settings_version().await.unwrap().unwrap();
    let mut invalid = latest.settings.clone();
    invalid["worker.qa_flag_threshold"] = json!(2.5);
    let bad_version = test
        .store
        .create_settings_version(&sap_store::NewSettingsVersion {
            expected_version: latest.version,
            settings: invalid,
            before: latest.settings.clone(),
            author: "node-a".into(),
            reason: "corrupt version for failure test".into(),
            validation: json!({}),
            restored_from: None,
        })
        .await
        .unwrap();
    let error = refresh_once(&test.store, &node_c).await.unwrap_err();
    assert!(error.contains("qa_flag_threshold"), "{error}");
    assert_eq!(node_c.applied_version().await, new_version);
    let alerts = test.store.list_settings_alerts(20).await.unwrap();
    assert!(alerts.iter().any(|alert| alert.node_id == "node-c"
        && alert.attempted_version == bad_version.version
        && alert.last_good_version == new_version
        && alert.error.contains("qa_flag_threshold")));
    let status = test
        .json(
            reqwest::Method::GET,
            "/v1/admin/settings/status",
            &settings_key,
            None,
        )
        .await;
    assert!(status["nodes"].as_array().unwrap().iter().any(|node| {
        node["node_id"] == "node-c"
            && node["last_good_version"] == new_version
            && node["last_error"].is_string()
    }));
    assert!(
        status["alerts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|alert| alert["node_id"] == "node-c")
    );
    test.cleanup().await;
}

#[tokio::test]
async fn pipeline_changes_require_license_compliance_and_evaluation_gate() {
    let (pipeline_config, pipeline_root) = managed_pipeline_config(&[
        ("asr-a", "allowed"),
        ("asr-b", "allowed"),
        ("licensed-x", "not_allowed"),
    ])
    .await;
    let test = setup_with_pipeline(424284, TestConfig::default(), Some(pipeline_config)).await;
    let admin = test.admin_key().await;
    let settings_key = test.create_credential(&admin, &["settings"]).await;
    let current = test
        .json(
            reqwest::Method::GET,
            "/v1/admin/settings",
            &settings_key,
            None,
        )
        .await;
    let version = current["version"].as_i64().unwrap();
    assert_eq!(current["settings"]["pipeline.asr"][0]["model"], "asr-a");

    let ungated = test
        .request(
            reqwest::Method::POST,
            "/v1/admin/settings",
            &settings_key,
            Some(json!({
                "expected_version": version,
                "reason": "switch model without gate",
                "settings": {
                    "pipeline.asr": [{"model": "asr-b", "url": "http://127.0.0.1:9000", "weight": 1.0}]
                }
            })),
        )
        .await;
    assert_eq!(ungated.status(), 400);
    let error = ungated.text().await.unwrap();
    assert!(error.contains("evaluation gate"), "{error}");

    let current = test
        .json(
            reqwest::Method::GET,
            "/v1/admin/settings",
            &settings_key,
            None,
        )
        .await;
    let version = current["version"].as_i64().unwrap();
    let restricted = test
        .request(
            reqwest::Method::POST,
            "/v1/admin/settings",
            &settings_key,
            Some(json!({
                "expected_version": version,
                "reason": "switch to restricted model",
                "settings": {
                    "pipeline.asr": [{"model": "licensed-x", "url": "http://127.0.0.1:9000", "weight": 1.0}]
                }
            })),
        )
        .await;
    assert_eq!(restricted.status(), 400);
    let error = restricted.text().await.unwrap();
    assert!(
        error.contains("commercial use") || error.contains("evaluation gate"),
        "{error}"
    );

    // Record a passing gate for asr-b then the panel can select it.
    let manifest = ModelManifest::load(&pipeline_root.join("manifests/asr-b.toml")).unwrap();
    test.store
        .record_model_evaluation_gate(
            &manifest.id,
            &manifest.version,
            &manifest.binding().checksum,
            "golden-test",
            true,
            &json!({"passed": true}),
        )
        .await
        .unwrap();
    let current = test
        .json(
            reqwest::Method::GET,
            "/v1/admin/settings",
            &settings_key,
            None,
        )
        .await;
    let version = current["version"].as_i64().unwrap();
    let gated = test
        .json(
            reqwest::Method::POST,
            "/v1/admin/settings",
            &settings_key,
            Some(json!({
                "expected_version": version,
                "reason": "gated model switch",
                "settings": {
                    "pipeline.asr": [{"model": "asr-b", "url": "http://127.0.0.1:9000", "weight": 1.0}]
                }
            })),
        )
        .await;
    assert_eq!(gated["applied"], true, "{gated}");
    assert_eq!(gated["settings"]["pipeline.asr"][0]["model"], "asr-b");
    let _ = std::fs::remove_dir_all(pipeline_root);
    test.cleanup().await;
}

#[tokio::test]
async fn tenant_overrides_validate_enforce_limits_and_scope_compliance() {
    let test = setup(424285, TestConfig::default()).await;
    let admin = test.admin_key().await;
    let settings_key = test.create_credential(&admin, &["settings"]).await;
    let full_key = test.create_credential(&admin, &["full"]).await;
    let tenant: Value = test
        .json(
            reqwest::Method::POST,
            "/v1/admin/tenants",
            &full_key,
            Some(json!({"name": format!("settings-tenant-{}", uuid::Uuid::new_v4().simple())})),
        )
        .await;
    let tenant_id = tenant["id"].as_str().unwrap().to_owned();

    let default_view = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/admin/tenants/{tenant_id}/settings"),
            &settings_key,
            None,
        )
        .await;
    assert_eq!(default_view["allowed_models"], json!([]));

    for bad in [
        json!({"limits": {"unknown_dimension": 1}}),
        json!({"limits": {"concurrent_jobs": -2}}),
        json!({"spend_reset_period": "sometimes"}),
        json!({"markup_bps": 100001}),
        json!({"compliance_level": "open"}),
        json!({"allowed_models": ["a", "a"]}),
    ] {
        let response = test
            .request(
                reqwest::Method::PUT,
                &format!("/v1/admin/tenants/{tenant_id}/settings"),
                &settings_key,
                Some(bad),
            )
            .await;
        assert_eq!(response.status(), 400);
    }

    let saved = test
        .json(
            reqwest::Method::PUT,
            &format!("/v1/admin/tenants/{tenant_id}/settings"),
            &settings_key,
            Some(json!({
                "limits": {"concurrent_jobs": 3},
                "spend_reset_period": "monthly",
                "markup_bps": 250,
                "compliance_level": "private",
                "allowed_models": ["asr-a"]
            })),
        )
        .await;
    assert_eq!(saved["limits"]["concurrent_jobs"], 3);
    assert_eq!(saved["spend_reset_period"], "monthly");
    assert_eq!(saved["markup_bps"], 250);
    assert_eq!(saved["compliance_level"], "private");
    assert_eq!(saved["allowed_models"], json!(["asr-a"]));

    let tenant_id_typed = TenantId(uuid::Uuid::parse_str(&tenant_id).unwrap());
    let policy = test
        .store
        .quota_policy_by_scope(tenant_id_typed, "tenant", &tenant_id, "concurrent_jobs")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(policy.limit_value, 3);

    // Loosening tenant compliance above the deployment default needs full + reason.
    let forbidden = test
        .request(
            reqwest::Method::PUT,
            &format!("/v1/admin/tenants/{tenant_id}/settings"),
            &settings_key,
            Some(json!({"compliance_level": "baa", "reason": "settings scope"})),
        )
        .await;
    assert_eq!(forbidden.status(), 403);
    let no_reason = test
        .request(
            reqwest::Method::PUT,
            &format!("/v1/admin/tenants/{tenant_id}/settings"),
            &full_key,
            Some(json!({"compliance_level": "baa"})),
        )
        .await;
    assert_eq!(no_reason.status(), 400);
    let loosened = test
        .json(
            reqwest::Method::PUT,
            &format!("/v1/admin/tenants/{tenant_id}/settings"),
            &full_key,
            Some(json!({
                "compliance_level": "baa",
                "reason": "tenant BAA agreement",
                "limits": {"concurrent_jobs": 5}
            })),
        )
        .await;
    assert_eq!(loosened["compliance_level"], "baa");

    // Tenant compliance override affects new session policies and settings version is stamped.
    let app: Value = test
        .json(
            reqwest::Method::POST,
            "/v1/admin/apps",
            &full_key,
            Some(json!({"tenant_id": tenant_id, "name": "settings-app"})),
        )
        .await;
    let app_id = AppId(uuid::Uuid::parse_str(app["id"].as_str().unwrap()).unwrap());
    test.store.allow_destination(app_id, "local").await.unwrap();
    let app_key: Value = test
        .json(
            reqwest::Method::POST,
            &format!("/v1/admin/apps/{}/keys", app["id"].as_str().unwrap()),
            &full_key,
            Some(json!({"role": "member", "scopes": ["audio:write", "jobs:read"]})),
        )
        .await;
    let app_key = app_key["key"].as_str().unwrap();
    let uploaded: Value = test
        .client
        .post(format!("{}/v1/audio", test.base))
        .bearer_auth(app_key)
        .header("content-type", "audio/wav")
        .body(vec![0_u8; 64])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let recording_id = uploaded["recording_id"].as_str().unwrap();
    let session_id: String = {
        let record = test
            .store
            .get_recording(
                ResourceOwner {
                    tenant_id: tenant_id_typed,
                    app_id,
                },
                sap_domain::RecordingId(uuid::Uuid::parse_str(recording_id).unwrap()),
            )
            .await
            .unwrap()
            .unwrap();
        let session = test
            .store
            .get_session(
                ResourceOwner {
                    tenant_id: tenant_id_typed,
                    app_id,
                },
                record.session_id,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(session.policy["compliance"]["level"], "baa");
        assert!(session.policy["settings_version"].is_number());
        record.session_id.0.to_string()
    };
    let applied_version = test
        .json(
            reqwest::Method::GET,
            "/v1/admin/settings",
            &settings_key,
            None,
        )
        .await["version"]
        .as_i64()
        .unwrap();
    let transcript = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/sessions/{session_id}/transcript"),
            app_key,
            None,
        )
        .await;
    assert_eq!(transcript["settings_version"], applied_version);
    let audit = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/audit-records?session_id={session_id}"),
            app_key,
            None,
        )
        .await;
    assert_eq!(
        audit["records"][0]["parameters"]["settings_version"],
        applied_version
    );

    // Deleting the override restores deployment default tenant limits.
    test.json(
        reqwest::Method::DELETE,
        &format!("/v1/admin/tenants/{tenant_id}/settings"),
        &settings_key,
        None,
    )
    .await;
    let defaults = test.store.tenant_default_limits().await.unwrap();
    let default_jobs = defaults
        .into_iter()
        .find(|(dimension, _)| dimension == "concurrent_jobs")
        .unwrap()
        .1;
    let policy = test
        .store
        .quota_policy_by_scope(tenant_id_typed, "tenant", &tenant_id, "concurrent_jobs")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(policy.limit_value, default_jobs);
    test.cleanup().await;
}
