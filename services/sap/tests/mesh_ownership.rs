use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_cluster::{
    AdmissionPolicy, ClusterError, ClusterOptions, ClusterRelayMode, ForwardKind, ForwardRefusal,
    ForwardRequestHeader, Hardware, ModelKey, ModelPolicy, ModelRequirements, PeerDiscovery,
    StaticDiscovery, start_cluster,
};
use sap_domain::{DraftMode, RecordingSource, SessionStatus};
use sap_server::api;
use sap_server::auth::{AuthService, LOCAL_OWNER};
use sap_server::cluster::ForwardState;
use sap_server::config::ModelPipelineConfig;
use sap_server::model_pipeline::ModelPipelineRuntime;
use sap_store::Store;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

fn cluster_options(
    seeds: Vec<String>,
    admission: AdmissionPolicy,
    desired_models: BTreeMap<ModelKey, ModelRequirements>,
    loaded_models: BTreeSet<ModelKey>,
    forward: &ForwardState,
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
    options.forward = Some(forward.runtime());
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
                confidence: Default::default(),
                speech_second_check: Default::default(),
                filter_invented_text: true,
                gpu_worker: sap_server::config::GpuWorkerConfig::default(),
                worker_role: false,
                asr_batch: sap_processing::BatchConfig::default(),
            },
            None,
            sap_processing::DeploymentCompliance::default(),
        )
        .await
        .unwrap(),
    )
}

async fn next_json(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> Value {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .expect("message timeout")
            .expect("socket closed")
            .expect("socket error");
        if let Message::Text(text) = message {
            return serde_json::from_str(&text).expect("json message");
        }
    }
}

async fn next_type(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    expected: &str,
) -> Value {
    loop {
        let value = next_json(socket).await;
        if value["type"] == expected {
            return value;
        }
    }
}

fn wav_bytes() -> Vec<u8> {
    let data_len: u32 = 1600;
    let mut bytes = Vec::with_capacity(44 + data_len as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&16000_u32.to_le_bytes());
    bytes.extend_from_slice(&32000_u32.to_le_bytes());
    bytes.extend_from_slice(&2_u16.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    bytes.resize(44 + data_len as usize, 0);
    bytes
}

#[tokio::test]
async fn live_streams_forward_from_non_owner_gateway_to_owner() {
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
    let owner_forward = ForwardState::new();
    let gateway_forward = ForwardState::new();
    let owner = start_cluster(cluster_options(
        Vec::new(),
        admission.clone(),
        desired_models.clone(),
        BTreeSet::from([model.clone()]),
        &owner_forward,
    ))
    .await
    .unwrap();
    let seed = owner.direct_seed().expect("bound local address");
    let non_owner = start_cluster(cluster_options(
        vec![seed],
        admission,
        desired_models,
        BTreeSet::new(),
        &gateway_forward,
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

    let owner_state = api::AppState {
        cluster: Some(owner.clone()),
        scheduling: Default::default(),
        shutdown: Default::default(),
        store: store.clone(),
        auth: auth.clone(),
        audio_stores: audio_stores.clone(),
        speaker_sources: Default::default(),
        embedder: None,
        live_transcriber: None,
        pipeline: None,
        tts: None,
        agent: None,
        acoustic_wake: None,
        models: None,
        compliance: Default::default(),
        speech_second_check: Default::default(),
        filter_invented_text: true,
        audit: Default::default(),
        settings: Default::default(),
        email: None,
    };
    owner_forward.install(owner_state);
    let gateway_state = api::AppState {
        cluster: Some(non_owner.clone()),
        scheduling: Default::default(),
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
        speech_second_check: Default::default(),
        filter_invented_text: true,
        audit: Default::default(),
        settings: Default::default(),
        email: None,
    };
    gateway_forward.install(gateway_state.clone());
    let app = api::router(gateway_state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    // Client-draft session and recording streams flow through the gateway to the owner.
    let (mut session_socket, _) = tokio_tungstenite::connect_async(format!(
        "ws://{address}/v1/sessions/{client_session}/stream"
    ))
    .await
    .unwrap();
    assert_eq!(
        next_type(&mut session_socket, "snapshot").await["type"],
        "snapshot"
    );
    let wav = wav_bytes();
    let frame = sap_server::upload::encode_chunk(0, 0, 0, &wav);
    session_socket.send(Message::binary(frame)).await.unwrap();
    assert_eq!(
        next_type(&mut session_socket, "chunk_ack").await["type"],
        "chunk_ack"
    );
    session_socket.close(None).await.unwrap();
    drop(session_socket);

    // A fresh forwarded connection still works after the previous one closed.
    let (mut recording_socket, _) = tokio_tungstenite::connect_async(format!(
        "ws://{address}/v1/recordings/{client_recording}/stream"
    ))
    .await
    .unwrap();
    assert_eq!(
        next_type(&mut recording_socket, "snapshot").await["type"],
        "snapshot"
    );
    let frame = sap_server::upload::encode_chunk(0, 0, 1, &wav);
    recording_socket.send(Message::binary(frame)).await.unwrap();
    assert_eq!(
        next_type(&mut recording_socket, "chunk_ack").await["type"],
        "chunk_ack"
    );
    recording_socket.close(None).await.unwrap();

    let chunks = store
        .list_session_chunks(LOCAL_OWNER, client_session)
        .await
        .unwrap();
    assert_eq!(chunks.len(), 2);

    // Server-draft session and recording streams also reach the owner handler.
    let (mut server_session_socket, _) = tokio_tungstenite::connect_async(format!(
        "ws://{address}/v1/sessions/{server_session}/stream"
    ))
    .await
    .unwrap();
    assert_eq!(
        next_type(&mut server_session_socket, "snapshot").await["type"],
        "snapshot"
    );

    let (mut server_recording_socket, _) = tokio_tungstenite::connect_async(format!(
        "ws://{address}/v1/recordings/{server_recording}/stream"
    ))
    .await
    .unwrap();
    assert_eq!(
        next_type(&mut server_recording_socket, "snapshot").await["type"],
        "snapshot"
    );

    let (mut conversation_socket, _) = tokio_tungstenite::connect_async(format!(
        "ws://{address}/v1/conversations/{conversation}/stream"
    ))
    .await
    .unwrap();
    conversation_socket
        .send(Message::text(json!({"type": "stop"}).to_string()))
        .await
        .unwrap();
    assert_eq!(
        next_type(&mut conversation_socket, "stopped").await["type"],
        "stopped"
    );

    // The owner rejects forwarding requests for sessions it does not own (or that do
    // not exist) during the pre-accept handshake, before any stream frames flow.
    let mut ownership_header = ForwardRequestHeader {
        request_id: "owner-ownership-check".into(),
        kind: ForwardKind::SessionStream,
        tenant_id: LOCAL_OWNER.tenant_id.to_string(),
        app_id: LOCAL_OWNER.app_id.to_string(),
        resource_id: client_session.to_string(),
        after: 0,
        expires_at_ms: None,
        user_ref: None,
    };
    let refused = owner
        .forward_to(&non_owner.node_id(), ownership_header.clone())
        .await
        .err()
        .expect("non-owner must reject forwarding in accept");
    assert!(
        matches!(
            refused,
            ClusterError::ForwardRefused {
                ref node,
                refusal: ForwardRefusal::Unavailable { .. },
            } if *node == non_owner.node_id()
        ),
        "{refused:?}"
    );
    ownership_header.request_id = "missing-resource-check".into();
    ownership_header.resource_id = uuid::Uuid::new_v4().to_string();
    let refused = owner
        .forward_to(&non_owner.node_id(), ownership_header)
        .await
        .err()
        .expect("missing resource must be rejected in accept");
    assert!(
        matches!(
            refused,
            ClusterError::ForwardRefused {
                refusal: ForwardRefusal::Unavailable { .. },
                ..
            }
        ),
        "{refused:?}"
    );

    // A forwarded session stream carries the caller grant's expiry into the owner.
    let expired_header = ForwardRequestHeader {
        request_id: "expired-session-grant".into(),
        kind: ForwardKind::SessionStream,
        tenant_id: LOCAL_OWNER.tenant_id.to_string(),
        app_id: LOCAL_OWNER.app_id.to_string(),
        resource_id: client_session.to_string(),
        after: 0,
        expires_at_ms: Some(sap_cluster::unix_ms().saturating_sub(1_000)),
        user_ref: Some("forwarded-user".into()),
    };
    let mut expired_connection = non_owner
        .forward_to(&owner.node_id(), expired_header)
        .await
        .expect("owner should accept the forwarded session stream");
    tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(frame) = expired_connection.recv().await {
            let frame = frame.expect("forwarded frame");
            if let sap_cluster::ForwardFrame::Text(text) = frame
                && let Ok(value) = serde_json::from_str::<Value>(&text)
                && value["type"] == "error"
            {
                assert_eq!(value["code"], "credential_expired", "{value}");
                break;
            }
        }
    })
    .await
    .expect("forwarded expiry error not received");
    drop(expired_connection);

    // Closing the client WebSocket right after queued chunk/draft/finalize frames must
    // still flush those frames to the owner and finish the session.
    let flush_session = store
        .create_session(
            LOCAL_OWNER,
            "local",
            DraftMode::Client,
            "audio/wav",
            json!({}),
        )
        .await
        .unwrap();
    let (mut flush_socket, _) = tokio_tungstenite::connect_async(format!(
        "ws://{address}/v1/sessions/{flush_session}/stream"
    ))
    .await
    .unwrap();
    assert_eq!(
        next_type(&mut flush_socket, "snapshot").await["type"],
        "snapshot"
    );
    let frame = sap_server::upload::encode_chunk(0, 0, 0, &wav);
    flush_socket.send(Message::binary(frame)).await.unwrap();
    flush_socket
        .send(Message::text(
            json!({
                "type": "draft",
                "draft": {
                    "stream_id": 0,
                    "channel_index": 0,
                    "start_ms": 0,
                    "end_ms": 50,
                    "text": "flushed draft"
                }
            })
            .to_string(),
        ))
        .await
        .unwrap();
    flush_socket
        .send(Message::text(json!({"type": "close"}).to_string()))
        .await
        .unwrap();
    flush_socket.close(None).await.unwrap();
    drop(flush_socket);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let session = store
                .get_session(LOCAL_OWNER, flush_session)
                .await
                .unwrap()
                .unwrap();
            let chunks = store
                .list_session_chunks(LOCAL_OWNER, flush_session)
                .await
                .unwrap();
            let drafts = store.list_drafts(LOCAL_OWNER, flush_session).await.unwrap();
            if session.status == SessionStatus::Closed && chunks.len() == 1 && drafts.len() == 1 {
                assert_eq!(drafts[0].text, "flushed draft");
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("queued chunk/draft/finalize frames were not flushed after client close");

    server.abort();
    non_owner.shutdown().await.unwrap();
    owner.shutdown().await.unwrap();
    let _ = tokio::fs::remove_dir_all(root).await;
}
