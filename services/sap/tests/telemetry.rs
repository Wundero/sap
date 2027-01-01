use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{AudioObject, AudioObjectId, WorkKind};
use sap_processing::Transcriber;
use sap_server::api;
use sap_server::auth::{AuthService, LOCAL_OWNER};
use sap_store::Store;
use sap_telemetry::{SpanKind, Telemetry, TelemetryConfig, spec};
use serde_json::{Value, json};
use sqlx::Row as _;

fn test_db_url() -> String {
    std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into())
}

static GLOBAL_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn telemetry() -> Telemetry {
    sap_telemetry::install_global(TelemetryConfig {
        service_name: "sap-server".into(),
        service_role: "api+worker".into(),
        instance_id: format!("test-{}", uuid::Uuid::new_v4()),
        environment: "test".into(),
        ..TelemetryConfig::new("sap-server", "api+worker")
    })
}

async fn state(store: &Store, auth: AuthService) -> api::AppState {
    let root = std::env::temp_dir().join(format!("sap-telemetry-test-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        cluster: None,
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
        audit: Default::default(),
        settings: Default::default(),
        email: None,
        scheduling: Default::default(),
    }
}

fn wav_bytes() -> Vec<u8> {
    let samples: Vec<i16> = (0..16_000)
        .map(|index| {
            let t = index as f32 / 16_000.0;
            ((2.0 * std::f32::consts::PI * 440.0 * t).sin() * 8000.0) as i16
        })
        .collect();
    sap_processing::pcm16k_to_wav(&samples).unwrap()
}

#[tokio::test]
async fn api_trace_metrics_and_no_public_metrics_endpoint() {
    let _guard = GLOBAL_TEST_LOCK.lock().await;
    let telemetry = telemetry();
    let store = Store::connect(&test_db_url()).await.unwrap();
    let auth = AuthService::for_local_tests(store.clone()).await.unwrap();
    let app = api::router(state(&store, auth).await);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let client = reqwest::Client::new();
    let trace_id = "4bf92f3577b34da6a3ce929d0e0e4736";
    let traceparent = format!("00-{trace_id}-00f067aa0ba902b7-01");
    let response = client
        .get(format!("http://{address}/health"))
        .header("traceparent", &traceparent)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let spans = telemetry.take_spans();
    let server_span = spans
        .iter()
        .find(|span| {
            span.trace_id
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
                == trace_id
        })
        .expect("server span for incoming trace");
    assert_eq!(server_span.kind, SpanKind::Server);
    assert_eq!(server_span.name, "GET /health");
    let snapshot = telemetry.snapshot();
    let duration = snapshot
        .iter()
        .find(|point| {
            point.spec.name == spec::HTTP_SERVER_REQUEST_DURATION
                && point.labels.get("http.route").map(String::as_str) == Some("/health")
        })
        .expect("http duration metric with route label");
    assert!(matches!(
        duration.value,
        sap_telemetry::MetricValue::Histogram { count, .. } if count >= 1
    ));
    assert!(duration.labels.contains_key("http.response.status_code"));
    assert!(
        duration.labels.keys().all(|key| !key.contains("tenant")
            && !key.contains("user")
            && !key.contains("recording"))
    );

    let metrics = client
        .get(format!("http://{address}/metrics"))
        .send()
        .await
        .unwrap();
    assert_eq!(metrics.status(), 404);
    let v1_metrics = client
        .get(format!("http://{address}/v1/metrics"))
        .send()
        .await
        .unwrap();
    assert_eq!(v1_metrics.status(), 404);
}

#[tokio::test]
async fn job_trace_context_propagates_from_api_through_store_to_model_service() {
    let _guard = GLOBAL_TEST_LOCK.lock().await;
    let telemetry = telemetry();
    let store = Store::connect(&test_db_url()).await.unwrap();
    let _auth = AuthService::for_local_tests(store.clone()).await.unwrap();
    let audio_id = AudioObjectId::new();
    let wav = wav_bytes();
    store
        .create_audio(
            LOCAL_OWNER,
            &AudioObject {
                id: audio_id,
                destination: "local".into(),
                object_key: format!("telemetry-{audio_id}.wav"),
                media_type: "audio/wav".into(),
                size_bytes: i64::try_from(wav.len()).unwrap(),
            },
        )
        .await
        .unwrap();
    let queue = format!("telemetry-{}", uuid::Uuid::new_v4().simple());
    let api_trace = "00-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-00f067aa0ba902b7-01";
    let api_context = sap_telemetry::parse_traceparent(api_trace).unwrap();
    let job_id = sap_telemetry::with_trace_context(api_context.clone(), async {
        store
            .create_job_in(LOCAL_OWNER, audio_id, json!({"language": "en"}), &queue, 0)
            .await
            .unwrap()
    })
    .await;
    assert!(job_id.0 != uuid::Uuid::nil());
    let claim = store
        .claim_from(
            "telemetry-worker",
            &[WorkKind::Transcribe],
            std::slice::from_ref(&queue),
            Duration::from_secs(30),
        )
        .await
        .unwrap()
        .expect("claimed job");
    assert_eq!(claim.job_id, job_id);
    assert_eq!(claim.queue, queue);
    assert!(claim.queue_age < Duration::from_secs(60));
    let job_trace = sap_telemetry::parse_traceparent(
        claim
            .trace_parent
            .as_deref()
            .expect("job traceparent persisted"),
    )
    .unwrap();
    assert_eq!(job_trace.trace_id, api_context.trace_id);
    assert_ne!(job_trace.span_id, [0; 8]);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let app = Router::new()
        .route(
            "/asr",
            post(
                |State(tx): State<tokio::sync::mpsc::UnboundedSender<HeaderMap>>,
                 headers: HeaderMap| async move {
                    let _ = tx.send(headers);
                    Json(json!({"text": "hello", "tokens": [], "language": "en"}))
                },
            ),
        )
        .with_state(tx);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let job_span =
        telemetry.start_span_with_parent(Some(&job_trace), "job transcribe", SpanKind::Consumer);
    let job_context = job_span.context();
    let transcriber = sap_processing::SecondaryHttpTranscriber::new(format!("http://{address}"));
    let policy = sap_processing::TranscribePolicy::default();
    let transcript = sap_telemetry::with_trace_context(job_context.clone(), async {
        transcriber
            .transcribe(
                sap_processing::AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &policy,
            )
            .await
            .unwrap()
    })
    .await;
    job_span.end(sap_telemetry::SpanStatus::Ok);
    assert_eq!(transcript.utterances[0].text, "hello");
    let headers = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .expect("model request headers");
    let outbound = headers
        .get("traceparent")
        .and_then(|value| value.to_str().ok())
        .expect("traceparent sent to model service");
    let outbound_context = sap_telemetry::parse_traceparent(outbound).unwrap();
    assert_eq!(outbound_context.trace_id, api_context.trace_id);
    assert_ne!(outbound_context.span_id, api_context.span_id);
    assert_eq!(headers.get("tracestate"), None);

    let spans = telemetry.take_spans();
    let model_span = spans
        .iter()
        .find(|span| span.kind == SpanKind::Client && span.name == "transcribe whisper-large-v3")
        .expect("model client span");
    assert_eq!(model_span.trace_id, api_context.trace_id);
    assert_eq!(model_span.parent_span_id, Some(job_context.span_id));
    let snapshot = telemetry.snapshot();
    assert!(snapshot.iter().any(|point| {
        point.spec.name == spec::SAP_MODEL_AUDIO_SECONDS
            && point.labels.get("gen_ai.request.model").map(String::as_str)
                == Some("whisper-large-v3")
    }));
    assert!(snapshot.iter().any(|point| {
        point.spec.name == spec::GEN_AI_CLIENT_OPERATION_DURATION
            && point.labels.get("status").map(String::as_str) == Some("ok")
    }));
}

#[tokio::test]
async fn durable_minute_summaries_are_replica_idempotent_and_combinable() {
    let store = Store::connect(&test_db_url()).await.unwrap();
    let labels = [
        ("http.request.method", "POST"),
        ("http.route", "/v1/jobs"),
        ("http.response.status_code", "200"),
    ];
    let telemetry = Telemetry::new(TelemetryConfig {
        service_name: "sap-server".into(),
        service_role: "api".into(),
        instance_id: format!("replica-a-{}", uuid::Uuid::new_v4()),
        environment: "test".into(),
        ..TelemetryConfig::new("sap-server", "api")
    });
    telemetry.record_histogram(spec::HTTP_SERVER_REQUEST_DURATION, &labels, 0.02);
    telemetry.record_histogram(spec::HTTP_SERVER_REQUEST_DURATION, &labels, 0.4);
    let rows: Vec<_> = telemetry
        .take_minute_summaries()
        .into_iter()
        .filter(|row| row.metric == spec::HTTP_SERVER_REQUEST_DURATION)
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].count, 2);
    assert_eq!(rows[0].bucket_counts.iter().sum::<u64>(), 2);
    store.upsert_performance_summaries(&rows).await.unwrap();
    store.upsert_performance_summaries(&rows).await.unwrap();
    let replica_a = &rows[0].replica_id;
    let stored = sqlx::query(
        "SELECT count, sum, bucket_counts FROM performance_minute_summaries \
         WHERE replica_id = $1 AND metric = $2",
    )
    .bind(replica_a)
    .bind(spec::HTTP_SERVER_REQUEST_DURATION)
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].get::<i64, _>("count"), 2);
    assert!((stored[0].get::<f64, _>("sum") - 0.42).abs() < 1e-9);
    assert_eq!(
        stored[0]
            .get::<Vec<i64>, _>("bucket_counts")
            .iter()
            .sum::<i64>(),
        2
    );

    let mut replica_b = rows[0].clone();
    replica_b.replica_id = format!("replica-b-{}", uuid::Uuid::new_v4());
    store
        .upsert_performance_summaries(std::slice::from_ref(&replica_b))
        .await
        .unwrap();
    let combined_rows = sqlx::query(
        "SELECT count, sum, bucket_counts FROM performance_minute_summaries \
         WHERE minute = to_timestamp($1::bigint * 60) AND metric = $2 AND labels_key = $3 \
           AND replica_id = ANY($4)",
    )
    .bind(rows[0].minute)
    .bind(spec::HTTP_SERVER_REQUEST_DURATION)
    .bind(&rows[0].labels_key)
    .bind(vec![
        rows[0].replica_id.clone(),
        replica_b.replica_id.clone(),
    ])
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(
        combined_rows
            .iter()
            .map(|row| row.get::<i64, _>("count"))
            .sum::<i64>(),
        4
    );
    assert!(
        (combined_rows
            .iter()
            .map(|row| row.get::<f64, _>("sum"))
            .sum::<f64>()
            - 0.84)
            .abs()
            < 1e-9
    );
    assert_eq!(
        combined_rows
            .iter()
            .flat_map(|row| row.get::<Vec<i64>, _>("bucket_counts"))
            .sum::<i64>(),
        4
    );
    let _ = Instant::now();
}

#[tokio::test]
async fn queue_depth_query_reports_pending_and_oldest_age() {
    let store = Store::connect(&test_db_url()).await.unwrap();
    let _auth = AuthService::for_local_tests(store.clone()).await.unwrap();
    let audio_id = AudioObjectId::new();
    store
        .create_audio(
            LOCAL_OWNER,
            &AudioObject {
                id: audio_id,
                destination: "local".into(),
                object_key: format!("queue-depth-{audio_id}.wav"),
                media_type: "audio/wav".into(),
                size_bytes: 1,
            },
        )
        .await
        .unwrap();
    store
        .create_job(LOCAL_OWNER, audio_id, Value::Null)
        .await
        .unwrap();
    let depths = store.queue_depths().await.unwrap();
    let depth = depths
        .iter()
        .find(|depth| depth.queue == "default" && depth.work_kind == "transcribe")
        .expect("queue depth row");
    assert!(depth.pending >= 1);
    assert!(depth.oldest_pending_age_seconds.unwrap_or_default() >= 0.0);
}
