use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_cluster::{
    AdmissionPolicy, ClusterOptions, ClusterRelayMode, FreeCapacity, Hardware, ModelKey,
    ModelRequirements, StaticDiscovery, WorkKind, start_cluster,
};
use sap_domain::{ApiKeyId, AppId, TenantId};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, generate_api_key, hash_credential};
use sap_store::Store;
use serde_json::{Value, json};

async fn app_key(store: &Store, app_id: AppId, scopes: &[&str]) -> String {
    let principal = store.app_principal(app_id).await.unwrap().unwrap();
    let secret = generate_api_key("sapk_");
    let scopes: Vec<String> = scopes.iter().map(|scope| (*scope).to_owned()).collect();
    store
        .create_api_key(
            ApiKeyId::new(),
            principal,
            &hash_credential(&secret),
            "member",
            &scopes,
            None,
        )
        .await
        .unwrap();
    secret
}

async fn state(
    store: &Store,
    auth: AuthService,
    cluster: Option<sap_cluster::ClusterHandle>,
    root: &std::path::Path,
) -> api::AppState {
    let local = Arc::new(LocalAudioStore::new(root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    api::AppState {
        cluster,
        scheduling: Default::default(),
        shutdown: Default::default(),
        store: store.clone(),
        auth,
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
        speech_second_check: Default::default(),
        filter_invented_text: true,
        audit: Default::default(),
        settings: Default::default(),
        email: None,
    }
}

async fn serve(app: axum::Router) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    address
}

#[tokio::test]
async fn cluster_metrics_requires_protected_auth_scope_and_reports_empty_or_cluster_metrics() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424250)")
        .execute(&mut *db_lock)
        .await
        .unwrap();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tenant = TenantId::new();
    store
        .create_tenant(tenant, &format!("metrics-tenant-{suffix}"))
        .await
        .unwrap();
    let app_id = AppId::new();
    store
        .create_app(app_id, tenant, &format!("metrics-app-{suffix}"))
        .await
        .unwrap();
    let no_scope_key = app_key(&store, app_id, &["jobs:read"]).await;
    let metrics_key = app_key(&store, app_id, &["metrics:read"]).await;
    let root = std::env::temp_dir().join(format!("sap-metrics-test-{suffix}"));

    // Protected auth mode: missing auth is 401, wrong scope is 403, metrics:read succeeds
    // with an empty model map when clustering is disabled.
    let required_auth = AuthService::new(store.clone(), AuthMode::Required);
    let address = serve(api::router(
        state(&store, required_auth.clone(), None, &root).await,
    ))
    .await;
    let client = reqwest::Client::new();
    let base = format!("http://{address}");
    let unauthorized = client
        .get(format!("{base}/v1/cluster/metrics"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), 401);
    let forbidden = client
        .get(format!("{base}/v1/cluster/metrics"))
        .bearer_auth(&no_scope_key)
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden.status(), 403);
    let empty: Value = client
        .get(format!("{base}/v1/cluster/metrics"))
        .bearer_auth(&metrics_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(empty, json!({"models": {}}));

    // Disabled auth still reaches the protected route and returns an empty cluster map.
    let disabled_address = serve(api::router(
        state(
            &store,
            AuthService::for_local_tests(store.clone()).await.unwrap(),
            None,
            &root,
        )
        .await,
    ))
    .await;
    let disabled: Value = client
        .get(format!("http://{disabled_address}/v1/cluster/metrics"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(disabled, json!({"models": {}}));

    // With a cluster handle, the endpoint returns per-model copies/loaded/free slots.
    let model = ModelKey::new("asr", "1.0.0");
    let free_slots =
        FreeCapacity::from([(model.clone(), BTreeMap::from([(WorkKind::Live, 3_u32)]))]);
    let discovery: Arc<dyn sap_cluster::PeerDiscovery> = Arc::new(StaticDiscovery::default());
    let mut options = ClusterOptions::new(
        format!("sap-metrics-{suffix}"),
        AdmissionPolicy::new(Vec::new(), Some("metrics-secret".into())).unwrap(),
        discovery,
    );
    options.hardware = Hardware {
        cpu_cores: 4,
        memory_mb: 4_096,
        gpus: Vec::new(),
    };
    options.loaded_models = BTreeSet::from([model.clone()]);
    options.desired_models = BTreeMap::from([(
        model,
        ModelRequirements {
            memory_mb: 256,
            gpu_memory_mb: 0,
            policy: Default::default(),
        },
    )]);
    options.free_slots = free_slots;
    options.relay_mode = ClusterRelayMode::Disabled;
    options.bind_addr = Some("127.0.0.1:0".parse().unwrap());
    let cluster = start_cluster(options).await.unwrap();
    let cluster_address = serve(api::router(
        state(&store, required_auth, Some(cluster.clone()), &root).await,
    ))
    .await;
    let metrics: Value = client
        .get(format!("http://{cluster_address}/v1/cluster/metrics"))
        .bearer_auth(&metrics_key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let entry = &metrics["models"]["asr@1.0.0"];
    assert_eq!(entry["copies"], 1);
    assert_eq!(entry["loaded_copies"], 1);
    assert_eq!(entry["free_slots"]["live"], 3);

    cluster.shutdown().await.unwrap();
    let _ = tokio::fs::remove_dir_all(root).await;
}
