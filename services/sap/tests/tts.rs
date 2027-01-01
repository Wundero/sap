use std::sync::Arc;

use sap_audio_store::AudioStoreRegistry;
use sap_server::api;
use sap_server::tts::TtsService;
use sap_store::Store;
use serde_json::Value;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn app(primary: Option<String>, fallback: Option<String>) -> (Store, axum::Router) {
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
    let stores = std::collections::HashMap::new();
    let app = api::router(api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        cluster: None,
        shutdown: Default::default(),
        store: store.clone(),
        auth: auth.clone(),
        audio_stores: AudioStoreRegistry::new("local", stores).unwrap_or_else(|_| {
            let local: Arc<dyn sap_audio_store::AudioStore> =
                Arc::new(sap_audio_store::LocalAudioStore::new("/tmp/sap-tts-test"));
            AudioStoreRegistry::new(
                "local",
                std::collections::HashMap::from([("local".to_owned(), local)]),
            )
            .unwrap()
        }),
        speaker_sources: Default::default(),
        embedder: None,
        live_transcriber: None,
        pipeline: None,
        tts: Some(Arc::new(TtsService::new(
            primary,
            fallback,
            "default".into(),
        ))),
        agent: None,
        acoustic_wake: None,
        models: None,
        compliance: Default::default(),
        scheduling: Default::default(),
        audit: Default::default(),
        settings: Default::default(),
        email: None,
    });
    (store, app)
}

#[tokio::test]
async fn streams_from_primary_and_records_request_id() {
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/audio/speech"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"primary-audio".to_vec()))
        .mount(&upstream)
        .await;
    let (store, app) = app(Some(upstream.uri()), None).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let response = reqwest::Client::new()
        .post(format!("http://{address}/v1/tts/stream"))
        .json(&serde_json::json!({"text": "hello there", "voice": "v1"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::ACCEPTED);
    let id = response.headers()["x-tts-request-id"]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(!id.is_empty());
    assert_eq!(response.bytes().await.unwrap().as_ref(), b"primary-audio");
    let request_id: uuid::Uuid = id.parse().unwrap();
    let synthesize: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM usage_records \
         WHERE resource_id = $1 AND operation = 'synthesize' AND dimension = 'characters'",
    )
    .bind(request_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    let characters: f64 = sqlx::query_scalar(
        "SELECT amount FROM usage_records \
         WHERE resource_id = $1 AND operation = 'synthesize' AND dimension = 'characters'",
    )
    .bind(request_id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(synthesize, 1);
    assert_eq!(characters, 11.0);

    let cancelled = reqwest::Client::new()
        .post(format!("http://{address}/v1/tts/stream/{id}/cancel"))
        .send()
        .await
        .unwrap();
    assert_eq!(cancelled.status(), reqwest::StatusCode::NO_CONTENT);
    server.abort();
}

#[tokio::test]
async fn falls_back_when_primary_fails_and_rejects_unknown_cancel() {
    let primary = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/audio/speech"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&primary)
        .await;
    let fallback = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/audio/speech"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"fallback-audio".to_vec()))
        .mount(&fallback)
        .await;
    let (_store, app) = app(Some(primary.uri()), Some(fallback.uri())).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let response = reqwest::Client::new()
        .post(format!("http://{address}/v1/tts/stream"))
        .json(&serde_json::json!({"text": "hello there"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::ACCEPTED);
    assert_eq!(response.bytes().await.unwrap().as_ref(), b"fallback-audio");

    let bad = reqwest::Client::new()
        .post(format!(
            "http://{address}/v1/tts/stream/{}/cancel",
            uuid::Uuid::new_v4()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), reqwest::StatusCode::NOT_FOUND);
    let _: Value = serde_json::json!({});
    server.abort();
}

#[tokio::test]
async fn parses_streamed_usage_and_persists_compute_resources() {
    use base64::Engine as _;
    use sap_telemetry::{BatchBasis, MeasurementOutcome, ModelUsageReport};
    let upstream = MockServer::start().await;
    let mut report = ModelUsageReport::new("synthesize", "qwen3-tts");
    report.outcome = MeasurementOutcome::Succeeded;
    report.audio_seconds = Some(0.25);
    report.gpu_seconds = 0.5;
    report.gpu_memory_gb_seconds = 0.25;
    report.cpu_seconds = 0.1;
    report.ram_gb_seconds = 0.2;
    report.machine_seconds = 0.05;
    report.batch_basis = BatchBasis::Characters;
    report.mark_estimated("cpu_seconds");
    let audio_chunks = [b"RIFF-audio".as_slice(), b"chunk-two".as_slice()];
    let mut body = String::new();
    for chunk in audio_chunks {
        body.push_str(&format!(
            "{}\n",
            serde_json::json!({
                "type": "audio",
                "data": base64::engine::general_purpose::STANDARD.encode(chunk),
            })
        ));
    }
    body.push_str(&format!(
        "{}\n",
        serde_json::json!({"type": "usage", "usage": report})
    ));
    Mock::given(method("POST"))
        .and(path("/v1/audio/speech"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(body.into_bytes(), "application/x-ndjson"),
        )
        .mount(&upstream)
        .await;
    let (store, app) = app(Some(upstream.uri()), None).await;
    sap_server::usage::install_ledger_sink(store.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let response = reqwest::Client::new()
        .post(format!("http://{address}/v1/tts/stream"))
        .json(&serde_json::json!({"text": "hello there", "voice": "v1"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::ACCEPTED);
    let id: uuid::Uuid = response.headers()["x-tts-request-id"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        response.bytes().await.unwrap().as_ref(),
        audio_chunks.concat()
    );
    let mut rows = Vec::new();
    for _ in 0..40 {
        rows = sqlx::query_as::<_, (String, f64, String)>(
            "SELECT dimension, amount, quality FROM usage_records \
             WHERE resource_id = $1 AND operation = 'synthesize' ORDER BY dimension",
        )
        .bind(id)
        .fetch_all(store.pool())
        .await
        .unwrap();
        if rows.len() >= 5 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(
        rows.iter()
            .filter(|(dimension, _, _)| dimension != "characters")
            .count(),
        5,
        "{rows:?}"
    );
    assert!(
        rows.iter().any(
            |(dimension, amount, _)| dimension == "gpu_seconds" && (*amount - 0.5).abs() < 1e-6
        )
    );
    assert!(
        rows.iter()
            .any(|(dimension, _, quality)| dimension == "cpu_seconds" && quality == "estimated")
    );
    server.abort();
}
