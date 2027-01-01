use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_cluster::{
    AdmissionPolicy, ClusterOptions, ClusterRelayMode, Hardware, ModelKey, ModelPolicy,
    ModelRequirements, PeerDiscovery, StaticDiscovery, start_cluster,
};
use sap_domain::{DraftMode, RecordingSource};
use sap_server::api;
use sap_server::auth::{AuthService, LOCAL_OWNER};
use sap_server::config::ModelPipelineConfig;
use sap_server::model_pipeline::ModelPipelineRuntime;
use sap_store::Store;
use serde_json::json;

fn cluster_options(
    seeds: Vec<String>,
    admission: AdmissionPolicy,
    desired_models: BTreeMap<ModelKey, ModelRequirements>,
    loaded_models: BTreeSet<ModelKey>,
) -> ClusterOptions {
    let discovery: Arc<dyn PeerDiscovery> = Arc::new(StaticDiscovery::default());
    let mut options = ClusterOptions::new("sap-owner-test", admission, discovery);
    options.seeds = seeds;
    options.hardware = Hardware {
        cpu_cores: 4,
        memory_mb: 4_096,
        gpus: Vec::new(),
    };
    options.desired_models = desired_models;
    options.loaded_models = loaded_models;
    options.heartbeat_interval = Duration::from_millis(50);
    options.discovery_interval = Duration::from_millis(100);
    options.peer_timeout = Duration::from_millis(600);
    options.relay_mode = ClusterRelayMode::Disabled;
    options.bind_addr = Some("127.0.0.1:0".parse().unwrap());
    options
}

async fn unready_runtime(root: &std::path::Path) -> Arc<ModelPipelineRuntime> {
    let manifest_dir = root.join("manifests");
    std::fs::create_dir_all(&manifest_dir).unwrap();
    let manifest_path = manifest_dir.join("asr.toml");
    std::fs::write(
        &manifest_path,
        r#"
schema = 1
id = "asr"
version = "1.0.0"
backend = "sidecar"
protocol = "onnx_asr"

[capabilities]
stages = ["asr"]

[license]
spdx = "MIT"
commercial_use = "allowed"

[weights]
uri = "s3://models/asr/v1.bin"
sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
"#,
    )
    .unwrap();
    let spec: sap_processing::PipelineSpec =
        toml::from_str("asr = [{ model = \"asr\", url = \"http://127.0.0.1:9\" }]").unwrap();
    let registry = sap_processing::ModelRegistry::load_paths(
        std::slice::from_ref(&manifest_path),
        sap_processing::CompliancePolicy::default(),
    )
    .unwrap();
    let pipeline = sap_processing::ValidatedPipeline::from_spec(
        &spec,
        &registry,
        &sap_processing::BackendRegistry::with_sidecar(),
    )
    .unwrap();
    Arc::new(
        ModelPipelineRuntime::load_managed(
            ModelPipelineConfig {
                manifests: vec![manifest_path],
                cache_dir: root.join("cache"),
                compliance: sap_processing::CompliancePolicy::default(),
                spec,
                pipeline,
                s3: sap_processing::S3WeightConfig {
                    endpoint: "http://localhost:9000".into(),
                    bucket: "models".into(),
                    region: "us-east-1".into(),
                    access_key_id: "key".into(),
                    secret_access_key: "secret".into(),
                    session_token: None,
                },
                window_ms: 30_000,
            },
            None,
            sap_processing::DeploymentCompliance::default(),
        )
        .await
        .unwrap(),
    )
}

async fn assert_unavailable(url: String) {
    let error = tokio_tungstenite::connect_async(url)
        .await
        .expect_err("non-owner stream must be refused");
    match error {
        tokio_tungstenite::tungstenite::Error::Http(response) => {
            assert_eq!(response.status().as_u16(), 503);
        }
        other => panic!("expected HTTP unavailable response, got {other}"),
    }
}

#[tokio::test]
async fn live_streams_are_refused_on_non_owner_cluster_node() {
    let database_url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&database_url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424242)")
        .execute(&mut *db_lock)
        .await
        .unwrap();
    let auth = AuthService::for_local_tests(store.clone()).await.unwrap();
    let root = std::env::temp_dir().join(format!("sap-mesh-owner-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let audio_stores = AudioStoreRegistry::new(
        "local",
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]),
    )
    .unwrap();
    let runtime = unready_runtime(&root).await;
    let model = ModelKey::new("asr", "1.0.0");
    let desired_models = BTreeMap::from([(
        model.clone(),
        ModelRequirements {
            memory_mb: 256,
            gpu_memory_mb: 0,
            policy: ModelPolicy::default(),
        },
    )]);
    let admission = AdmissionPolicy::new(Vec::new(), Some("secret".into())).unwrap();
    let owner = start_cluster(cluster_options(
        Vec::new(),
        admission.clone(),
        desired_models.clone(),
        BTreeSet::from([model.clone()]),
    ))
    .await
    .unwrap();
    let seed = owner.direct_seed().expect("bound local address");
    let non_owner = start_cluster(cluster_options(
        vec![seed],
        admission,
        desired_models,
        BTreeSet::new(),
    ))
    .await
    .unwrap();
    let owner_id = owner.node_id();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let now = sap_cluster::unix_ms();
        if non_owner.state().healthy_nodes(now).len() == 2
            && non_owner.placement().primary(&model) == Some(&owner_id)
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "cluster placement did not choose the loaded owner"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let server_session = store
        .create_session(
            LOCAL_OWNER,
            "local",
            DraftMode::Server,
            "audio/wav",
            json!({}),
        )
        .await
        .unwrap();
    let server_recording = store
        .ensure_recording(LOCAL_OWNER, server_session, RecordingSource::Live)
        .await
        .unwrap();
    let client_session = store
        .create_session(
            LOCAL_OWNER,
            "local",
            DraftMode::Client,
            "audio/wav",
            json!({}),
        )
        .await
        .unwrap();
    let client_recording = store
        .ensure_recording(LOCAL_OWNER, client_session, RecordingSource::Live)
        .await
        .unwrap();
    let (conversation_session, conversation) = store
        .create_session_with_conversation(LOCAL_OWNER, "local", "audio/wav", json!({}), json!({}))
        .await
        .unwrap();
    let conversation_recording = store
        .ensure_recording(LOCAL_OWNER, conversation_session, RecordingSource::Live)
        .await
        .unwrap();
    assert_ne!(server_session, client_session);
    assert_ne!(server_recording, client_recording);
    assert_ne!(conversation_recording, server_recording);

    let app = api::router(api::AppState {
        cluster: Some(non_owner.clone()),
        shutdown: Default::default(),
        store: store.clone(),
        auth,
        audio_stores,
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
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    assert_unavailable(format!(
        "ws://{address}/v1/sessions/{server_session}/stream"
    ))
    .await;
    assert_unavailable(format!(
        "ws://{address}/v1/recordings/{server_recording}/stream"
    ))
    .await;
    assert_unavailable(format!(
        "ws://{address}/v1/recordings/{client_recording}/stream"
    ))
    .await;
    assert_unavailable(format!(
        "ws://{address}/v1/conversations/{conversation}/stream"
    ))
    .await;

    server.abort();
    non_owner.shutdown().await.unwrap();
    owner.shutdown().await.unwrap();
    let _ = tokio::fs::remove_dir_all(root).await;
}
