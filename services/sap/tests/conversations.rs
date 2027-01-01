use std::collections::HashMap;
use std::sync::Arc;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_server::agent::AgentService;
use sap_server::api;
use sap_server::tts::TtsService;
use sap_store::Store;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn conversation_turn_gets_answer_and_streams_spoken_reply() {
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
    let root = std::env::temp_dir().join(format!("sap-conv-test-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let llm = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "choices": [{"message": {"content": "Hi there"}}]
        })))
        .mount(&llm)
        .await;
    let tts = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/audio/speech"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"reply-audio".to_vec()))
        .mount(&tts)
        .await;

    let app = api::router(api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        cluster: None,
        shutdown: Default::default(),
        store: store.clone(),
        auth: auth.clone(),
        audio_stores: AudioStoreRegistry::new("local", stores).unwrap(),
        speaker_sources: Default::default(),
        embedder: None,
        live_transcriber: None,
        pipeline: None,
        tts: Some(Arc::new(TtsService::new(
            Some(tts.uri()),
            None,
            "default".into(),
        ))),
        agent: Some(Arc::new(AgentService::new(
            llm.uri(),
            "test-model".into(),
            None,
            "system".into(),
        ))),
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

    let conversation: serde_json::Value = client
        .post(format!("http://{address}/v1/conversations"))
        .json(&serde_json::json!({"voice": "v1", "language": "en"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = conversation["id"].as_str().unwrap();

    let turn: serde_json::Value = client
        .post(format!("http://{address}/v1/conversations/{id}/turns"))
        .json(&serde_json::json!({"text": "Hello"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(turn["reply"], "Hi there");
    let audio = client
        .post(format!(
            "http://{address}{}",
            turn["audio_url"].as_str().unwrap()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(audio.status(), reqwest::StatusCode::ACCEPTED);
    assert_eq!(audio.bytes().await.unwrap().as_ref(), b"reply-audio");
    let conversation_id: uuid::Uuid = id.parse().unwrap();
    let chat: (f64, String) = (
        sqlx::query_scalar(
            "SELECT amount FROM usage_records \
             WHERE conversation_id = $1 AND operation = 'chat' AND dimension = 'tokens'",
        )
        .bind(conversation_id)
        .fetch_one(store.pool())
        .await
        .unwrap(),
        sqlx::query_scalar(
            "SELECT quality FROM usage_records \
             WHERE conversation_id = $1 AND operation = 'chat' AND dimension = 'tokens'",
        )
        .bind(conversation_id)
        .fetch_one(store.pool())
        .await
        .unwrap(),
    );
    assert_eq!(chat, (4.0, "estimated".to_owned()));
    let synth_chars: f64 = sqlx::query_scalar(
        "SELECT SUM(amount)::float8 FROM usage_records \
         WHERE conversation_id = $1 AND operation = 'synthesize' AND dimension = 'characters'",
    )
    .bind(conversation_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(synth_chars, 8.0);

    assert_eq!(
        client
            .post(format!("http://{address}/v1/conversations/{id}/stop"))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::NO_CONTENT
    );
    let rejected = client
        .post(format!("http://{address}/v1/conversations/{id}/turns"))
        .json(&serde_json::json!({"text": "Again"}))
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), reqwest::StatusCode::BAD_REQUEST);
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}
