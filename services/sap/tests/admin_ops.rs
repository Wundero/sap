use std::collections::HashMap;
use std::sync::Arc;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{AppId, AudioObject, AudioObjectId, ResourceOwner, SessionId, TenantId};
use sap_processing::{
    BackendRegistry, CompliancePolicy, DeploymentCompliance, ModelRegistry, PipelineSpec,
    S3WeightConfig, ValidatedPipeline,
};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService};
use sap_server::config::ModelPipelineConfig;
use sap_server::model_pipeline::ModelPipelineRuntime;
use sap_store::{NewAdminShadowResult, NewModelAuditRecord, Store};
use serde_json::{Value, json};

struct TestServer {
    store: Store,
    client: reqwest::Client,
    base: String,
    model_id: String,
    manifest_path: std::path::PathBuf,
    root: std::path::PathBuf,
    server: tokio::task::JoinHandle<()>,
    _lock: sqlx::pool::PoolConnection<sqlx::Postgres>,
}

fn manifest_toml(
    id: &str,
    version: &str,
    checksum: &str,
    license: &str,
    commercial_use: &str,
) -> String {
    format!(
        r#"
schema = 1
id = "{id}"
version = "{version}"
backend = "sidecar"
protocol = "onnx_asr"

[capabilities]
stages = ["asr"]
languages = ["en"]

[license]
spdx = "{license}"
commercial_use = "{commercial_use}"

[compliance]
level = "private"
zero_retention = true
foreign_residency = false

[weights]
uri = "s3://sap-models/{id}/{version}/model.bin"
sha256 = "{checksum}"
"#
    )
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
    let root = std::env::temp_dir().join(format!("sap-admin-ops-test-{}", uuid::Uuid::new_v4()));
    let manifest_dir = root.join("manifests");
    std::fs::create_dir_all(&manifest_dir).unwrap();
    let model_id = format!("ops-model-{}", uuid::Uuid::new_v4().simple());
    let manifest_path = manifest_dir.join(format!("{model_id}.toml"));
    std::fs::write(
        &manifest_path,
        manifest_toml(&model_id, "1.0.0", &"a".repeat(64), "Apache-2.0", "allowed"),
    )
    .unwrap();
    let spec: PipelineSpec = toml::from_str(&format!(
        "asr = [{{ model = \"{model_id}\", url = \"http://127.0.0.1:9\" }}]"
    ))
    .unwrap();
    let registry = ModelRegistry::load_paths(
        std::slice::from_ref(&manifest_path),
        CompliancePolicy::default(),
    )
    .unwrap();
    let pipeline =
        ValidatedPipeline::from_spec(&spec, &registry, &BackendRegistry::with_sidecar()).unwrap();
    let config = ModelPipelineConfig {
        manifests: vec![manifest_path.clone()],
        cache_dir: root.join("cache"),
        compliance: CompliancePolicy::default(),
        spec,
        pipeline,
        s3: S3WeightConfig {
            endpoint: "http://localhost:9000".into(),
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
    let runtime = Arc::new(
        ModelPipelineRuntime::load_managed(config, None, DeploymentCompliance::default())
            .await
            .unwrap(),
    );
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
        pipeline: Some(runtime),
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
        model_id,
        manifest_path,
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

    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        key: &str,
        body: Option<Value>,
        actor: Option<&str>,
    ) -> reqwest::Response {
        let mut request = self
            .client
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(key);
        if let Some(actor) = actor {
            request = request.header("x-sap-actor", actor);
        }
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
        actor: Option<&str>,
    ) -> Value {
        let response = self.request(method, path, key, body, actor).await;
        let status = response.status();
        let text = response.text().await.unwrap();
        assert!(status.is_success(), "request failed with {status}: {text}");
        serde_json::from_str(&text).unwrap_or(Value::Null)
    }

    async fn cleanup(self) {
        self.server.abort();
        let _ = tokio::fs::remove_dir_all(self.root).await;
    }
}

fn evaluation_body(model_id: &str, version: &str, checksum: &str, passed: bool) -> Value {
    json!({
        "model_id": model_id,
        "model_version": version,
        "checksum": checksum,
        "golden_version": "golden-v1",
        "golden_commit": "a".repeat(64),
        "split": "test",
        "candidate_system": "candidate",
        "current_system": "current",
        "passed": passed,
        "missing_items": 0,
        "metrics": [{
            "slot": "wer",
            "candidate": 0.12,
            "current": 0.15,
            "passed": passed,
        }],
    })
}

#[tokio::test]
async fn admin_ops_scopes_reads_privacy_and_audit() {
    let test = setup(424280).await;
    let legacy = test.admin_key().await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();

    let (_read_id, read_key) = test.create_credential(&legacy, &["read_only"]).await;
    let (_billing_id, billing_key) = test.create_credential(&legacy, &["billing"]).await;
    let (_tenants_id, tenants_key) = test.create_credential(&legacy, &["tenants"]).await;
    let (_settings_id, settings_key) = test.create_credential(&legacy, &["settings"]).await;
    let (panel_id, panel_key) = test.create_credential(&legacy, &["full"]).await;

    let tenant = TenantId::new();
    test.store
        .create_tenant(tenant, &format!("ops-tenant-{suffix}"))
        .await
        .unwrap();
    let app = AppId::new();
    test.store
        .create_app(app, tenant, &format!("ops-app-{suffix}"))
        .await
        .unwrap();
    let owner = ResourceOwner {
        tenant_id: tenant,
        app_id: app,
    };

    // Job/work queue/worker/model data with secrets that must never surface.
    let audio = AudioObject {
        id: AudioObjectId::new(),
        destination: "local".into(),
        object_key: format!("secret-key-{suffix}"),
        media_type: "audio/wav".into(),
        size_bytes: 10,
    };
    test.store.create_audio(owner, &audio).await.unwrap();
    let secret_policy = json!({
        "prompt": "secret prompt text",
        "hints": ["secret hint"],
        "keyterms": ["secret keyterm"],
        "user_ref": "patient-user-ref",
    });
    let job_id = test
        .store
        .create_job_in(owner, audio.id, secret_policy, "batch", 1)
        .await
        .unwrap();
    let work = test
        .store
        .claim_from(
            "worker-a",
            &[sap_domain::WorkKind::Transcribe],
            &["batch".into()],
            std::time::Duration::from_secs(3600),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(work.job_id, job_id);
    sqlx::query("UPDATE work_items SET last_error = 'secret raw worker error' WHERE job_id = $1")
        .bind(job_id.0)
        .execute(test.store.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE jobs SET user_ref = 'patient-user-ref', status = 'failed' WHERE id = $1")
        .bind(job_id.0)
        .execute(test.store.pool())
        .await
        .unwrap();
    // A pending job so queue summaries and job pagination have another row.
    let pending_audio = AudioObject {
        id: AudioObjectId::new(),
        destination: "local".into(),
        object_key: format!("pending-key-{suffix}"),
        media_type: "audio/wav".into(),
        size_bytes: 10,
    };
    test.store
        .create_audio(owner, &pending_audio)
        .await
        .unwrap();
    let pending_job = test
        .store
        .create_job_in(owner, pending_audio.id, json!({}), "default", 0)
        .await
        .unwrap();

    let owner_binding = "a".repeat(64);
    test.store
        .append_model_audit(
            owner,
            &[NewModelAuditRecord {
                session_id: Some(SessionId::new()),
                job_id: Some(job_id),
                model_id: test.model_id.clone(),
                model_version: "1.0.0".into(),
                model_checksum: owner_binding.clone(),
                purpose: "asr".into(),
                compliance_level: "private".into(),
                zero_retention: true,
                allow_foreign_residency: false,
                compliance_overridden: false,
                override_reason: Some("secret override reason".into()),
                subject_ref: Some("patient-user-ref".into()),
                parameters: json!({"language": "en", "prompt": "secret prompt text"}),
            }],
            &[],
        )
        .await
        .unwrap();

    // Scope matrix: reads require read_only/settings/full/legacy; writes require settings/full/legacy.
    let reads = [
        "/v1/admin/jobs".to_owned(),
        format!("/v1/admin/jobs/{}", job_id.0),
        "/v1/admin/queues".to_owned(),
        "/v1/admin/workers".to_owned(),
        "/v1/admin/models".to_owned(),
        format!("/v1/admin/models/{}", test.model_id),
        format!("/v1/admin/models/{}/versions", test.model_id),
        "/v1/admin/model-evaluations".to_owned(),
        "/v1/admin/model-shadows".to_owned(),
        "/v1/admin/cluster".to_owned(),
    ];
    let keys: HashMap<&str, &str> = HashMap::from([
        ("read_only", read_key.as_str()),
        ("billing", billing_key.as_str()),
        ("tenants", tenants_key.as_str()),
        ("settings", settings_key.as_str()),
        ("full", panel_key.as_str()),
        ("legacy", legacy.as_str()),
    ]);
    for path in &reads {
        for (scope, key) in &keys {
            let status = test
                .request(reqwest::Method::GET, path, key, None, None)
                .await
                .status();
            let allowed = matches!(*scope, "read_only" | "settings" | "full" | "legacy");
            if allowed {
                assert_eq!(status, 200, "GET {path} with {scope}");
            } else {
                assert_eq!(status, 403, "GET {path} with {scope}");
            }
        }
    }
    let writes = [
        (
            "/v1/admin/model-evaluations".to_owned(),
            json!(evaluation_body(
                &test.model_id,
                "0.0.0",
                &"d".repeat(64),
                false
            )),
        ),
        (
            format!("/v1/admin/models/{}/promote", test.model_id),
            json!({"manifest": manifest_toml("other-model", "1.0.0", &"a".repeat(64), "Apache-2.0", "allowed")}),
        ),
        (
            format!("/v1/admin/models/{}/rollback", test.model_id),
            Value::Null,
        ),
    ];
    for (path, body) in &writes {
        for (scope, key) in &keys {
            let response = test
                .request(reqwest::Method::POST, path, key, Some(body.clone()), None)
                .await;
            let status = response.status();
            let allowed = matches!(*scope, "settings" | "full" | "legacy");
            if allowed {
                assert_ne!(status, 403, "POST {path} with {scope}");
            } else {
                assert_eq!(status, 403, "POST {path} with {scope}");
            }
        }
    }

    // Jobs list/detail/pagination/privacy.
    let jobs = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/admin/jobs?tenant_id={}&limit=1", tenant.0),
            &read_key,
            None,
            None,
        )
        .await;
    let items = jobs["jobs"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert!(jobs["next_cursor"].is_string());
    let next_cursor = jobs["next_cursor"].as_str().unwrap();
    let jobs_page2 = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/admin/jobs?tenant_id={}&cursor={next_cursor}", tenant.0),
            &read_key,
            None,
            None,
        )
        .await;
    assert_eq!(jobs_page2["jobs"].as_array().unwrap().len(), 1);
    let filtered = test
        .json(
            reqwest::Method::GET,
            &format!(
                "/v1/admin/jobs?tenant_id={}&queue=batch&model_id={}",
                tenant.0, test.model_id
            ),
            &read_key,
            None,
            None,
        )
        .await;
    assert_eq!(filtered["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["jobs"][0]["id"], job_id.0.to_string());
    let detail = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/admin/jobs/{}", job_id.0),
            &read_key,
            None,
            None,
        )
        .await;
    assert_eq!(detail["models"][0]["model_id"], test.model_id);
    assert_eq!(detail["error_code"], "job_failed");
    let serialized = format!("{jobs} {jobs_page2} {filtered} {detail}");
    for secret in [
        "secret prompt text",
        "secret hint",
        "secret keyterm",
        "patient-user-ref",
        "secret raw worker error",
        "secret override reason",
        "secret-key-",
    ] {
        assert!(
            !serialized.contains(secret),
            "admin job response leaked {secret}"
        );
    }
    assert!(!serialized.contains("secret-key-"));
    let _ = pending_job;

    let queues = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/admin/queues?tenant_id={}", tenant.0),
            &read_key,
            None,
            None,
        )
        .await;
    let batch = queues["queues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|queue| queue["queue"] == "batch")
        .unwrap();
    assert_eq!(batch["leased"], 1);
    let default = queues["queues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|queue| queue["queue"] == "default")
        .unwrap();
    assert_eq!(default["pending"], 1);
    assert!(default["oldest_pending_at"].is_string());

    let workers = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/admin/workers?tenant_id={}", tenant.0),
            &read_key,
            None,
            None,
        )
        .await;
    let worker = workers["workers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|worker| worker["worker_id"] == "worker-a")
        .unwrap();
    assert_eq!(worker["active_leases"], 1);
    assert_eq!(worker["queues"], json!(["batch"]));
    assert_eq!(worker["kinds"], json!(["transcribe"]));

    let models = test
        .json(
            reqwest::Method::GET,
            "/v1/admin/models",
            &read_key,
            None,
            None,
        )
        .await;
    let model = models["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|model| model["model_id"] == test.model_id)
        .unwrap();
    assert_eq!(model["spdx"], "Apache-2.0");
    assert_eq!(model["commercial_use"], "allowed");
    assert_eq!(model["backend"], "sidecar");
    assert_eq!(model["compliance_level"], "private");
    let model_detail = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/admin/models/{}", test.model_id),
            &read_key,
            None,
            None,
        )
        .await;
    assert_eq!(model_detail["model_id"], test.model_id);
    assert_eq!(
        test.request(
            reqwest::Method::GET,
            "/v1/admin/models/missing-model",
            &read_key,
            None,
            None,
        )
        .await
        .status(),
        404
    );

    let cluster = test
        .json(
            reqwest::Method::GET,
            "/v1/admin/cluster",
            &read_key,
            None,
            None,
        )
        .await;
    assert_eq!(cluster["enabled"], false);
    assert_eq!(cluster["nodes"], json!([]));

    // Shadow result reads.
    let shadow_session = SessionId::new();
    test.store
        .record_admin_model_shadow(&NewAdminShadowResult {
            model_id: test.model_id.clone(),
            model_version: "1.0.0".into(),
            checksum: owner_binding.clone(),
            session_id: Some(shadow_session),
            job_id: Some(job_id),
            outcome: "succeeded".into(),
            error_code: None,
            latency_ms: 123,
            utterances: Some(4),
        })
        .await
        .unwrap();
    test.store
        .record_admin_model_shadow(&NewAdminShadowResult {
            model_id: test.model_id.clone(),
            model_version: "1.0.0".into(),
            checksum: owner_binding.clone(),
            session_id: Some(shadow_session),
            job_id: Some(job_id),
            outcome: "failed".into(),
            error_code: Some("shadow_failed".into()),
            latency_ms: 50,
            utterances: None,
        })
        .await
        .unwrap();
    let shadows = test
        .json(
            reqwest::Method::GET,
            &format!(
                "/v1/admin/model-shadows?model_id={}&job_id={}&outcome=failed",
                test.model_id, job_id.0
            ),
            &read_key,
            None,
            None,
        )
        .await;
    let results = shadows["results"].as_array().unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["error_code"], "shadow_failed");
    assert_eq!(results[0]["session_id"], shadow_session.0.to_string());
    assert!(results[0].get("transcript").is_none());

    // Evaluations and promotion gate.
    let failed_id = test
        .json(
            reqwest::Method::POST,
            "/v1/admin/model-evaluations",
            &settings_key,
            Some(evaluation_body(
                &test.model_id,
                "1.1.0",
                &"b".repeat(64),
                false,
            )),
            Some("operator-1"),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let evaluations = test
        .json(
            reqwest::Method::GET,
            &format!(
                "/v1/admin/model-evaluations?model_id={}&model_version=1.1.0",
                test.model_id
            ),
            &read_key,
            None,
            None,
        )
        .await;
    assert_eq!(evaluations["evaluations"][0]["id"], failed_id);
    assert_eq!(evaluations["evaluations"][0]["passed"], false);
    assert_eq!(evaluations["evaluations"][0]["failed_metrics"], 1);

    let candidate_1_1 = manifest_toml(
        &test.model_id,
        "1.1.0",
        &"b".repeat(64),
        "Apache-2.0",
        "allowed",
    );
    let gate_rejected = test
        .request(
            reqwest::Method::POST,
            &format!("/v1/admin/models/{}/promote", test.model_id),
            &settings_key,
            Some(json!({"manifest": candidate_1_1})),
            Some("operator-1"),
        )
        .await;
    assert_eq!(gate_rejected.status(), 409);
    let gate_message = gate_rejected.text().await.unwrap();
    assert!(gate_message.contains("evaluation gate"), "{gate_message}");

    // Non-commercial licence is rejected by licence validation before the gate.
    let restricted = test
        .request(
            reqwest::Method::POST,
            &format!("/v1/admin/models/{}/promote", test.model_id),
            &settings_key,
            Some(json!({
                "manifest": manifest_toml(
                    &test.model_id,
                    "1.2.0",
                    &"e".repeat(64),
                    "CC-BY-NC-4.0",
                    "not_allowed"
                )
            })),
            Some("operator-1"),
        )
        .await;
    assert_eq!(restricted.status(), 400);
    let restricted_message = restricted.text().await.unwrap();
    assert!(
        restricted_message.contains("does not allow commercial use"),
        "{restricted_message}"
    );

    // Record a passing gate and promote.
    test.json(
        reqwest::Method::POST,
        "/v1/admin/model-evaluations",
        &settings_key,
        Some(evaluation_body(
            &test.model_id,
            "1.1.0",
            &"b".repeat(64),
            true,
        )),
        Some("operator-2"),
    )
    .await;
    let promoted = test
        .json(
            reqwest::Method::POST,
            &format!("/v1/admin/models/{}/promote", test.model_id),
            &settings_key,
            Some(json!({"manifest": candidate_1_1})),
            Some("operator-2"),
        )
        .await;
    assert_eq!(promoted["model_id"], test.model_id);
    assert_eq!(promoted["active_version"], "1.1.0");
    assert_eq!(promoted["retired_version"], Value::Null);
    assert!(
        std::fs::read_to_string(&test.manifest_path)
            .unwrap()
            .contains("version = \"1.1.0\"")
    );

    // No retired version yet: rollback conflicts.
    let no_retired = test
        .request(
            reqwest::Method::POST,
            &format!("/v1/admin/models/{}/rollback", test.model_id),
            &settings_key,
            None,
            Some("operator-2"),
        )
        .await;
    assert_eq!(no_retired.status(), 409);

    // Immutable version conflict: a passing evaluation does not allow rewriting 1.1.0.
    test.json(
        reqwest::Method::POST,
        "/v1/admin/model-evaluations",
        &settings_key,
        Some(evaluation_body(
            &test.model_id,
            "1.1.0",
            &"c".repeat(64),
            true,
        )),
        Some("operator-2"),
    )
    .await;
    let immutable = test
        .request(
            reqwest::Method::POST,
            &format!("/v1/admin/models/{}/promote", test.model_id),
            &settings_key,
            Some(json!({
                "manifest": manifest_toml(
                    &test.model_id,
                    "1.1.0",
                    &"c".repeat(64),
                    "Apache-2.0",
                    "allowed"
                )
            })),
            Some("operator-2"),
        )
        .await;
    assert_eq!(immutable.status(), 409);

    // Promote an older version then roll back to the retired one.
    let candidate_1_0 = manifest_toml(
        &test.model_id,
        "1.0.0",
        &"a".repeat(64),
        "Apache-2.0",
        "allowed",
    );
    test.json(
        reqwest::Method::POST,
        "/v1/admin/model-evaluations",
        &settings_key,
        Some(evaluation_body(
            &test.model_id,
            "1.0.0",
            &"a".repeat(64),
            true,
        )),
        Some("operator-3"),
    )
    .await;
    let promoted_old = test
        .json(
            reqwest::Method::POST,
            &format!("/v1/admin/models/{}/promote", test.model_id),
            &panel_key,
            Some(json!({"manifest": candidate_1_0})),
            Some("operator-3"),
        )
        .await;
    assert_eq!(promoted_old["active_version"], "1.0.0");
    assert_eq!(promoted_old["retired_version"], "1.1.0");

    let versions = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/admin/models/{}/versions", test.model_id),
            &read_key,
            None,
            None,
        )
        .await;
    let versions = versions["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(
        versions
            .iter()
            .filter(|version| version["active"] == true)
            .count(),
        1
    );

    let rolled_back = test
        .json(
            reqwest::Method::POST,
            &format!("/v1/admin/models/{}/rollback", test.model_id),
            &settings_key,
            None,
            Some("operator-4"),
        )
        .await;
    assert_eq!(rolled_back["active_version"], "1.1.0");
    assert_eq!(rolled_back["retired_version"], "1.0.0");
    assert!(
        std::fs::read_to_string(&test.manifest_path)
            .unwrap()
            .contains("version = \"1.1.0\"")
    );

    // Audit records before/after values, reported actor, credential id and no manifest text.
    let audit = test
        .json(
            reqwest::Method::GET,
            "/v1/admin/audit?action=model.promote&limit=10",
            &read_key,
            None,
            None,
        )
        .await;
    let items = audit["items"].as_array().unwrap();
    assert!(!items.is_empty());
    assert!(
        items.iter().any(|item| {
            item["reported_actor"] == "operator-2"
                && item["after"]["model_version"] == "1.1.0"
                && item["actor_key_id"].is_string()
        }),
        "{audit}"
    );
    let audit_serialized = audit.to_string();
    assert!(!audit_serialized.contains("schema = 1"));
    assert!(!audit_serialized.contains("s3://sap-models"));

    let rollback_audit = test
        .json(
            reqwest::Method::GET,
            "/v1/admin/audit?action=model.rollback",
            &read_key,
            None,
            None,
        )
        .await;
    assert!(
        rollback_audit["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["reported_actor"] == "operator-4")
    );

    let _ = panel_id;
    test.cleanup().await;
}

struct ShadowStub;

#[async_trait::async_trait]
impl sap_processing::Transcriber for ShadowStub {
    async fn transcribe(
        &self,
        _audio: sap_processing::AudioInput<'_>,
        _policy: &sap_processing::TranscribePolicy,
    ) -> Result<sap_domain::Transcript, sap_processing::TranscribeError> {
        Ok(sap_domain::Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            status: sap_domain::TranscriptStatus::Final,
            language: Some("en".into()),
            utterances: Vec::new(),
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            languages: vec!["en".into()],
            language_evidence: None,
        })
    }
}

#[tokio::test]
async fn shadow_spawn_records_safe_summary() {
    let test = setup(424281).await;
    let legacy = test.admin_key().await;
    let (_read_id, read_key) = test.create_credential(&legacy, &["read_only"]).await;
    let manifest = sap_processing::ModelManifest::load(&test.manifest_path).unwrap();
    let spec: PipelineSpec = toml::from_str(&format!(
        "asr = [{{ model = \"{}\", url = \"http://127.0.0.1:9\" }}]",
        test.model_id
    ))
    .unwrap();
    let registry = ModelRegistry::load_paths(
        std::slice::from_ref(&test.manifest_path),
        CompliancePolicy::default(),
    )
    .unwrap();
    let bindings =
        ValidatedPipeline::from_spec(&spec, &registry, &BackendRegistry::with_sidecar()).unwrap();
    let built = sap_processing::BuiltPipeline {
        bindings,
        asr: Arc::new(ShadowStub),
        transcriber: Arc::new(ShadowStub),
        shadow: vec![sap_processing::BuiltShadowSlot {
            model: manifest.binding(),
            share: 1.0,
            transcriber: Arc::new(ShadowStub),
        }],
    };
    let session_id = SessionId::new();
    let job_id = sap_domain::JobId::new();
    let selected = sap_server::model_pipeline::spawn_shadow_evaluation(
        test.store.clone(),
        Arc::new(built),
        session_id.to_string(),
        Some(session_id),
        Some(job_id),
        b"audio".to_vec(),
        "audio/wav".into(),
        sap_processing::TranscribePolicy::default(),
        None,
    );
    assert_eq!(selected, 1);
    let mut found = Vec::new();
    for _ in 0..100 {
        found = test
            .store
            .list_admin_model_shadows(&sap_store::AdminModelShadowFilter {
                session_id: Some(session_id),
                job_id: Some(job_id),
                limit: 10,
                ..Default::default()
            })
            .await
            .unwrap();
        if !found.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].model_id, test.model_id);
    assert_eq!(found[0].outcome, "succeeded");
    assert_eq!(found[0].utterances, Some(0));
    assert_eq!(found[0].error_code, None);

    let shadows = test
        .json(
            reqwest::Method::GET,
            &format!("/v1/admin/model-shadows?session_id={}", session_id.0),
            &read_key,
            None,
            None,
        )
        .await;
    assert_eq!(shadows["results"].as_array().unwrap().len(), 1);
    let serialized = shadows.to_string();
    assert!(!serialized.contains("audio"));
    test.cleanup().await;
}
