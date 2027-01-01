use std::collections::HashMap;
use std::sync::Arc;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_server::api;
use sap_server::models::ModelStore;
use sap_store::Store;
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn model_proxy_downloads_verifies_caches_and_serves_ranges() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let auth = sap_server::auth::AuthService::for_local_tests(store.clone())
        .await
        .unwrap();
    let upstream = MockServer::start().await;
    let bytes = b"hello model bytes".to_vec();
    let checksum = sap_server::upload::sha256_hex(&bytes);
    Mock::given(method("GET"))
        .and(path("/model.bin"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes.clone()))
        .expect(1)
        .mount(&upstream)
        .await;
    let root = std::env::temp_dir().join(format!("sap-model-test-{}", uuid::Uuid::new_v4()));
    tokio::fs::create_dir_all(&root).await.unwrap();
    let manifest = root.join("manifest.json");
    std::fs::write(
        &manifest,
        json!({
            "models": [{
                "id": "test-model",
                "name": "Test Model",
                "files": [{
                    "name": "model.bin",
                    "url": format!("{}/model.bin", upstream.uri()),
                    "sha256": checksum,
                    "media_type": "application/octet-stream",
                    "size_bytes": bytes.len()
                }]
            }]
        })
        .to_string(),
    )
    .unwrap();
    let models = ModelStore::from_path(&manifest, root.join("cache")).unwrap();
    let audio_root = root.join("audio");
    let local = Arc::new(LocalAudioStore::new(&audio_root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let app = api::router(api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        cluster: None,
        shutdown: Default::default(),
        store,
        auth,
        audio_stores: AudioStoreRegistry::new("local", stores).unwrap(),
        speaker_sources: Default::default(),
        embedder: None,
        live_transcriber: None,
        pipeline: None,
        tts: None,
        agent: None,
        acoustic_wake: None,
        models: Some(Arc::new(models)),
        compliance: Default::default(),
        scheduling: Default::default(),
        audit: Default::default(),
        settings: Default::default(),
        email: None,
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();

    let manifest_body: serde_json::Value = client
        .get(format!("http://{address}/v1/models"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(manifest_body["models"][0]["id"], "test-model");

    let response = client
        .get(format!(
            "http://{address}/v1/models/test-model/files/model.bin"
        ))
        .header("Range", "bytes=6-10")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(&response.bytes().await.unwrap()[..], b"model");
    // A second full request is served from cache (mock expectation allows one upstream call).
    let full = client
        .get(format!(
            "http://{address}/v1/models/test-model/files/model.bin"
        ))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(&full[..], &bytes[..]);
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}
