use std::sync::Arc;

use async_trait::async_trait;
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_processing::{AudioInput, Embedder, ModelInfo, TranscribeError};
use sap_server::api;
use sap_store::Store;
use serde_json::Value;

struct FakeEmbedder;

#[async_trait]
impl Embedder for FakeEmbedder {
    async fn embed(&self, audio: AudioInput<'_>) -> Result<Vec<f32>, TranscribeError> {
        Ok(vec![audio.bytes.len() as f32, 0.5, 0.25])
    }

    fn model(&self) -> ModelInfo {
        ModelInfo::new("fake-embedder", "1")
    }
}

#[tokio::test]
async fn speaker_sample_api_stores_computes_and_deletes_sample() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let auth = sap_server::auth::AuthService::for_local_tests(store.clone())
        .await
        .unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424242)")
        .execute(&mut *db_lock)
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("sap-snippet-test-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: std::collections::HashMap<String, Arc<dyn AudioStore>> =
        std::collections::HashMap::from([(
            "local".to_owned(),
            local.clone() as Arc<dyn AudioStore>,
        )]);
    let registry = AudioStoreRegistry::new("local", stores).unwrap();
    let app = api::router(api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        cluster: None,
        shutdown: Default::default(),
        store: store.clone(),
        auth: auth.clone(),
        audio_stores: registry.clone(),
        speaker_sources: Default::default(),
        embedder: Some(Arc::new(FakeEmbedder)),
        live_transcriber: None,
        pipeline: None,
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
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();

    for candidate_names in [
        serde_json::json!([" "]),
        serde_json::json!(["Dr. Test", "dr. test"]),
        serde_json::json!(["x".repeat(129)]),
        serde_json::json!(vec!["name"; 129]),
    ] {
        let rejected = client
            .post(format!("http://{address}/v1/speakers"))
            .json(&serde_json::json!({
                "external_id": uuid::Uuid::new_v4().to_string(),
                "candidate_names": candidate_names,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(rejected.status(), reqwest::StatusCode::BAD_REQUEST);
    }

    let speaker: Value = client
        .post(format!("http://{address}/v1/speakers"))
        .json(&serde_json::json!({
            "external_id": uuid::Uuid::new_v4().to_string(),
            "display_name": "Test",
            "candidate_names": ["Dr. Test", "Test"]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let speaker_id = speaker["id"].as_str().unwrap();
    assert_eq!(
        speaker["candidate_names"],
        serde_json::json!(["Dr. Test", "Test"])
    );

    let sample: Value = client
        .post(format!("http://{address}/v1/speakers/{speaker_id}/samples"))
        .header("Content-Type", "audio/wav")
        .body(b"sample-audio".to_vec())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let sample_id = sample["id"].as_str().unwrap();

    let detail: Value = client
        .get(format!("http://{address}/v1/speakers/{speaker_id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        detail["candidate_names"],
        serde_json::json!(["Dr. Test", "Test"])
    );
    assert_eq!(detail["samples"].as_array().unwrap().len(), 1);

    sqlx::query(
        "UPDATE speaker_samples SET embedding_model = 'old-model', embedding = ARRAY[0.0] \
         WHERE id = $1",
    )
    .bind(sample_id.parse::<uuid::Uuid>().unwrap())
    .execute(store.pool())
    .await
    .unwrap();
    let refreshed =
        sap_server::reembedding::reembed_stale_samples(&store, &registry, &FakeEmbedder)
            .await
            .unwrap();
    assert!(refreshed >= 1);
    let (model, embedding): (String, Vec<f64>) =
        sqlx::query_as("SELECT embedding_model, embedding FROM speaker_samples WHERE id = $1")
            .bind(sample_id.parse::<uuid::Uuid>().unwrap())
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(model, "fake-embedder@1");
    assert_eq!(embedding.len(), 3);

    let key = format!(
        "speakers/{speaker_id}/samples/{}",
        sample["audio_id"].as_str().unwrap()
    );
    assert!(local.head(&key).await.is_ok());

    let deleted = client
        .delete(format!(
            "http://{address}/v1/speakers/{speaker_id}/samples/{sample_id}"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), reqwest::StatusCode::NO_CONTENT);
    assert!(local.head(&key).await.is_err());

    let no_embedder_app = api::router(api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        cluster: None,
        shutdown: Default::default(),
        store: store.clone(),
        auth,
        audio_stores: registry,
        speaker_sources: Default::default(),
        embedder: None,
        live_transcriber: None,
        pipeline: None,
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
    let no_embedder_address = listener.local_addr().unwrap();
    let no_embedder_server =
        tokio::spawn(async move { axum::serve(listener, no_embedder_app).await.unwrap() });
    let missing = client
        .post(format!(
            "http://{no_embedder_address}/v1/speakers/{speaker_id}/samples"
        ))
        .header("Content-Type", "audio/wav")
        .body(b"sample-audio".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    no_embedder_server.abort();

    let deleted = client
        .delete(format!("http://{address}/v1/speakers/{speaker_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), reqwest::StatusCode::NO_CONTENT);
    assert_eq!(
        client
            .get(format!("http://{address}/v1/speakers/{speaker_id}"))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::NOT_FOUND
    );
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}
