use std::sync::Arc;
use std::time::Duration;

use sap_core::types::{JobId, Segment, SpeakerCluster, TranscriptResult};
use sap_redis::pubsub::CompletionBridge;

fn make_test_audio_bytes() -> Vec<u8> {
    let samples = sap_audio::io::generate_sine_wave(440.0, 16000, 0.5);
    let path = std::env::temp_dir().join(format!("test_audio_{}.wav", uuid::Uuid::new_v4()));
    sap_audio::io::write_wav(&path, &samples, 16000).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    bytes
}

struct TestServer {
    port: u16,
    _handle: tokio::task::JoinHandle<()>,
    redis_conn: redis::aio::ConnectionManager,
    _temp_dir: tempfile::TempDir,
}

async fn start_server(max_wait: u64) -> TestServer {
    let temp_dir = tempfile::tempdir().unwrap();
    let redis_url_str = "redis://127.0.0.1:6379/";

    let client = redis::Client::open(redis_url_str).unwrap();
    let mut conn = client.get_connection_manager().await.unwrap();
    let _: () = redis::cmd("FLUSHDB").query_async(&mut conn).await.unwrap();

    let config = gateway::config::GatewayConfig {
        port: 0,
        redis_url: redis_url_str.to_string(),
        shared_volume_path: temp_dir.path().to_str().unwrap().to_string(),
        max_http_wait_seconds: max_wait,
        allow_private_webhook_urls: true,
    };

    let state = Arc::new(gateway::routes::AppState {
        conn: conn.clone(),
        config: config.clone(),
    });

    let router = gateway::routes::create_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let handle = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    tokio::time::sleep(Duration::from_millis(100)).await;

    TestServer {
        port,
        _handle: handle,
        redis_conn: conn,
        _temp_dir: temp_dir,
    }
}

fn make_result(job_id: &str) -> TranscriptResult {
    TranscriptResult {
        job_id: JobId::from(uuid::Uuid::parse_str(job_id).unwrap()),
        segments: vec![Segment {
            start: 0.0,
            end: 1.0,
            speaker: SpeakerCluster {
                cluster_id: "spk_0".into(),
                label: None,
                confidence: None,
            },
            language: "en".into(),
            text: "hello world".into(),
            confidence: 0.95,
            escalated: false,
            escalation_failed: false,
            snr: None,
            agreement_score: None,
            flagged_for_review: false,
            hypotheses: None,
            contested_spans: None,
            channel: None,
            keyterms: None,
        }],
        dominant_language: Some("en".into()),
        duration_seconds: 0.5,
        completed_at: chrono::Utc::now(),
    }
}

fn multipart_form(audio_bytes: Vec<u8>) -> reqwest::multipart::Form {
    let request_json = serde_json::json!({
        "audio_path": "",
        "num_speakers": null,
        "keyterms": null,
        "language": "en",
        "webhook_url": null
    });
    multipart_form_with_request(audio_bytes, request_json)
}

fn multipart_form_with_request(
    audio_bytes: Vec<u8>,
    request_json: serde_json::Value,
) -> reqwest::multipart::Form {
    let audio_part = reqwest::multipart::Part::bytes(audio_bytes)
        .file_name("test.wav")
        .mime_str("audio/wav")
        .unwrap();

    reqwest::multipart::Form::new()
        .part("audio", audio_part)
        .text("request", request_json.to_string())
}

/// A full V2 request exercising every new field.
fn v2_request_json() -> serde_json::Value {
    serde_json::json!({
        "audio_path": "",
        "num_speakers": { "min": 2, "max": 4 },
        "keyterms": ["AGI", { "keys": ["CBT", "see BT"] }],
        "language": "en",
        "webhook_url": null,
        "prompt": "A medical review meeting.",
        "find_replace": [
            { "key": "CBT", "value": "cognitive behavioural therapy", "replace": true }
        ],
        "mode": "pharmaceutical",
        "filter_filler_words": true,
        "speaker_labels": { "spk_0": "Clinician", "spk_1": "Patient" },
        "replace_labels_in_transcript": false,
        "channel_speakers": [
            {
                "speaker_source": null,
                "num_speakers": { "min": null, "max": 3 },
                "speaker_labels": { "spk_1": "Patient" }
            }
        ]
    })
}

#[tokio::test]
async fn health_endpoint_returns_200() {
    let server = start_server(60).await;
    let url = format!("http://127.0.0.1:{}/health", server.port);

    let resp = reqwest::get(&url).await.unwrap();
    assert_eq!(resp.status(), 200);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"], "ok");
}

#[tokio::test]
async fn post_multipart_max_wait_zero_returns_202() {
    let server = start_server(0).await;
    let url = format!("http://127.0.0.1:{}/v1/transcriptions", server.port);

    let client = reqwest::Client::new();
    let resp = client
        .post(&url)
        .multipart(multipart_form(make_test_audio_bytes()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 202);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["job_id"].is_string());
    assert_eq!(body["status"], "pending");
}

#[tokio::test]
async fn v2_request_fields_persist_into_request_json_hash() {
    let server = start_server(0).await;
    let url = format!("http://127.0.0.1:{}/v1/transcriptions", server.port);

    let client = reqwest::Client::new();
    let resp = client
        .post(&url)
        .multipart(multipart_form_with_request(
            make_test_audio_bytes(),
            v2_request_json(),
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 202);

    let body: serde_json::Value = resp.json().await.unwrap();
    let job_id = body["job_id"].as_str().unwrap();

    let mut conn = server.redis_conn.clone();
    let stored: Option<String> = redis::cmd("HGET")
        .arg(format!("job:{job_id}"))
        .arg("request_json")
        .query_async(&mut conn)
        .await
        .unwrap();
    let stored = stored.expect("request_json present in job hash");
    let parsed: serde_json::Value = serde_json::from_str(&stored).expect("stored JSON parses");

    // Every V2 field round-trips verbatim into the stored hash value.
    assert_eq!(
        parsed["num_speakers"],
        serde_json::json!({ "min": 2, "max": 4 })
    );
    assert_eq!(
        parsed["keyterms"],
        serde_json::json!(["AGI", { "keys": ["CBT", "see BT"] }])
    );
    assert_eq!(
        parsed["prompt"],
        serde_json::json!("A medical review meeting.")
    );
    assert_eq!(
        parsed["find_replace"],
        serde_json::json!([
            { "key": "CBT", "value": "cognitive behavioural therapy", "replace": true, "keys": null }
        ])
    );
    assert_eq!(parsed["mode"], serde_json::json!("pharmaceutical"));
    assert_eq!(parsed["filter_filler_words"], serde_json::json!(true));
    assert_eq!(
        parsed["replace_labels_in_transcript"],
        serde_json::json!(false)
    );
    assert_eq!(
        parsed["speaker_labels"],
        serde_json::json!({ "spk_0": "Clinician", "spk_1": "Patient" })
    );
    assert_eq!(
        parsed["channel_speakers"],
        serde_json::json!([
            {
                "speaker_source": null,
                "num_speakers": { "min": null, "max": 3 },
                "speaker_labels": { "spk_1": "Patient" }
            }
        ])
    );

    let _: () = redis::cmd("DEL")
        .arg(format!("job:{job_id}"))
        .query_async(&mut conn)
        .await
        .unwrap();
}

#[tokio::test]
async fn post_multipart_held_connection_receives_result() {
    let server = start_server(60).await;
    let url = format!("http://127.0.0.1:{}/v1/transcriptions", server.port);

    let redis_url = "redis://127.0.0.1:6379/";
    let pub_client = redis::Client::open(redis_url).unwrap();
    let mut pub_conn = pub_client.get_connection_manager().await.unwrap();

    let watcher = tokio::spawn(async move {
        let result: redis::RedisResult<redis::Value> = redis::cmd("XREAD")
            .arg("BLOCK")
            .arg("10000")
            .arg("STREAMS")
            .arg("q:preprocess")
            .arg("$")
            .query_async(&mut pub_conn)
            .await;

        if let Ok(redis::Value::Bulk(streams)) = result {
            if let Some(redis::Value::Bulk(stream_result)) = streams.first() {
                // stream_result = ["q:preprocess", entries_list]
                if let Some(redis::Value::Bulk(entries_list)) = stream_result.iter().skip(1).next()
                {
                    // entries_list = [entry_item] where entry_item = [id, fields]
                    if let Some(redis::Value::Bulk(entry_item)) = entries_list.first() {
                        if let Some(redis::Value::Bulk(fields)) = entry_item.iter().skip(1).next() {
                            let data_idx = fields
                                .iter()
                                .position(|v| matches!(v, redis::Value::Data(d) if d == b"data"));
                            if let Some(idx) = data_idx {
                                if let Some(redis::Value::Data(data_bytes)) =
                                    fields.iter().nth(idx + 1)
                                {
                                    let data_str = String::from_utf8_lossy(data_bytes);
                                    if let Ok(preprocess_msg) =
                                        serde_json::from_str::<serde_json::Value>(&data_str)
                                    {
                                        let job_id = preprocess_msg["job_id"].as_str().unwrap();
                                        let result = make_result(job_id);

                                        let inner_client = redis::Client::open(redis_url).unwrap();
                                        let inner_conn =
                                            inner_client.get_connection_manager().await.unwrap();
                                        let mut bridge =
                                            CompletionBridge::new(inner_conn, redis_url);
                                        bridge.publish_completion(job_id, &result).await.unwrap();
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    });

    tokio::time::sleep(Duration::from_millis(200)).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(&url)
        .multipart(multipart_form(make_test_audio_bytes()))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["job_id"].is_string());
    assert!(body["segments"].is_array());
    assert_eq!(body["segments"][0]["text"], "hello world");

    let _ = tokio::time::timeout(Duration::from_secs(5), watcher).await;
}

#[tokio::test]
async fn get_job_status_returns_202_for_pending() {
    let server = start_server(0).await;
    let base_url = format!("http://127.0.0.1:{}", server.port);

    let client = reqwest::Client::new();
    let resp = client
        .post(&format!("{base_url}/v1/transcriptions"))
        .multipart(multipart_form(make_test_audio_bytes()))
        .send()
        .await
        .unwrap();
    let body: serde_json::Value = resp.json().await.unwrap();
    let job_id = body["job_id"].as_str().unwrap();

    let status_url = format!("{base_url}/v1/transcriptions/{job_id}");
    let resp = reqwest::get(&status_url).await.unwrap();
    assert_eq!(resp.status(), 202);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["job_id"], job_id);
    assert_eq!(body["status"], "pending");
}

#[tokio::test]
async fn get_job_status_returns_200_for_completed() {
    let server = start_server(0).await;
    let base_url = format!("http://127.0.0.1:{}", server.port);

    let client = reqwest::Client::new();
    let resp = client
        .post(&format!("{base_url}/v1/transcriptions"))
        .multipart(multipart_form(make_test_audio_bytes()))
        .send()
        .await
        .unwrap();
    let body: serde_json::Value = resp.json().await.unwrap();
    let job_id = body["job_id"].as_str().unwrap();

    let result = make_result(job_id);
    let mut job_state = sap_redis::job_state::JobState::new(server.redis_conn.clone());
    job_state.set_result(job_id, &result).await.unwrap();
    job_state.set_status(job_id, "completed").await.unwrap();

    let status_url = format!("{base_url}/v1/transcriptions/{job_id}");
    let resp = reqwest::get(&status_url).await.unwrap();
    assert_eq!(resp.status(), 200);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["job_id"], job_id);
    assert!(body["segments"].is_array());
    assert_eq!(body["segments"][0]["text"], "hello world");
}

#[tokio::test]
async fn get_job_status_returns_404_for_unknown() {
    let server = start_server(60).await;
    let base_url = format!("http://127.0.0.1:{}", server.port);

    let fake_id = uuid::Uuid::new_v4().to_string();
    let url = format!("{base_url}/v1/transcriptions/{fake_id}");
    let resp = reqwest::get(&url).await.unwrap();
    assert_eq!(resp.status(), 404);
}

#[tokio::test]
async fn client_disconnect_does_not_cancel_job() {
    let server = start_server(60).await;
    let base_url = format!("http://127.0.0.1:{}", server.port);

    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(200))
        .build()
        .unwrap();

    let _ = client
        .post(&format!("{base_url}/v1/transcriptions"))
        .multipart(multipart_form(make_test_audio_bytes()))
        .send()
        .await;

    tokio::time::sleep(Duration::from_millis(500)).await;

    let mut conn = server.redis_conn.clone();
    let keys: Vec<String> = redis::cmd("KEYS")
        .arg("job:*")
        .query_async(&mut conn)
        .await
        .unwrap();

    assert!(
        !keys.is_empty(),
        "Job should exist in Redis after client disconnect"
    );

    let job_key = &keys[0];
    let status: Option<String> = redis::cmd("HGET")
        .arg(job_key)
        .arg("status")
        .query_async(&mut conn)
        .await
        .unwrap();

    assert_eq!(status.as_deref(), Some("pending"));
}
