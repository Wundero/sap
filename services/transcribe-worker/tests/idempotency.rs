//! Idempotency tests for transcribe-worker — handler skips transcription on redelivery.

use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use redis::cmd;
use sap_core::types::JobId;
use sap_core::usage::{UsageAccumulator, UsageContext};
use sap_model::asr_primary::VllmAsrClient;
use sap_queue::messages::TranscribeMessage;
use sap_queue::streams::Q_ALIGN_MERGE;
use std::path::Path;
use transcribe_worker::handler::process;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn get_test_conn() -> ConnectionManager {
    let client = redis::Client::open("redis://127.0.0.1:6379/").expect("redis client");
    client
        .get_connection_manager()
        .await
        .expect("connection manager")
}

async fn cleanup_keys(conn: &mut ConnectionManager, keys: &[String]) {
    for k in keys {
        let _: () = cmd("DEL").arg(k).query_async(conn).await.unwrap();
    }
}

async fn stream_len(conn: &mut ConnectionManager, stream: &str) -> usize {
    cmd("XLEN").arg(stream).query_async(conn).await.unwrap_or(0)
}

async fn setup_segments(conn: &mut ConnectionManager, shared_volume: &Path, job_id: &JobId) {
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let seg_dir = shared_volume.join(&job_id_str).join("segments");
    std::fs::create_dir_all(&seg_dir).unwrap();
    write_wav(&seg_dir.join("seg_0.wav"));

    let _: () = cmd("HSET")
        .arg(&job_key)
        .arg("segment_count")
        .arg(1)
        .query_async(conn)
        .await
        .unwrap();
}

fn transcribe_msg(job_id: JobId) -> TranscribeMessage {
    TranscribeMessage {
        job_id,
        audio_path: "/tmp/idem-test.wav".into(),
        keyterms: None,
        prompt: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    }
}

fn write_wav(path: &Path) {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec).expect("create wav writer");
    for _ in 0..800 {
        writer.write_sample(0_i16).expect("write sample");
    }
    writer.finalize().expect("finalize wav");
}

fn success_body(text: &str) -> serde_json::Value {
    serde_json::json!({
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": [{ "type": "text", "text": text }]
            },
            "logprobs": [
                { "token": "hello", "logprob": -0.1,
                  "top_logprobs": [{ "token": "hello", "logprob": -0.1 }] }
            ],
            "finish_reason": "stop",
        }]
    })
}

#[tokio::test]
async fn test_idempotent_handler_skips_transcription_on_redelivery() {
    // Given: diarize already completed, one segment, ASR mock that succeeds once
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let server = MockServer::start().await;
    // `up_to_n_times(1)` — a second transcription attempt would find no matching
    // mock and fail, proving the redelivery path skips the ASR call entirely.
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(success_body("hello world")))
        .up_to_n_times(1)
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let mut conn = get_test_conn().await;
    cleanup_keys(&mut conn, &[job_key.clone(), Q_ALIGN_MERGE.to_string()]).await;
    setup_segments(&mut conn, dir.path(), &job_id).await;

    let _: () = cmd("HSET")
        .arg(&job_key)
        .arg("diarize_done")
        .arg("1")
        .query_async(&mut conn)
        .await
        .expect("hset diarize_done");

    let client = VllmAsrClient::new(server.uri());

    // When: first call — transcribe_done not set, transcription runs
    let mut c1 = conn.clone();
    process(
        transcribe_msg(job_id),
        &client,
        &mut c1,
        dir.path().to_str().unwrap(),
    )
    .await
    .expect("process first call");

    // Then: transcription_result stored and transcribe_done set
    let result1: String = conn
        .hget(&job_key, "transcription_result")
        .await
        .expect("hget transcription_result first call");
    let parsed1: serde_json::Value = serde_json::from_str(&result1).expect("parse first result");
    assert_eq!(parsed1["segments"][0]["text"], "hello world");

    let done1: Option<String> = conn
        .hget(&job_key, "transcribe_done")
        .await
        .expect("hget transcribe_done first call");
    assert_eq!(done1.as_deref(), Some("1"));

    let len1 = stream_len(&mut conn, Q_ALIGN_MERGE).await;
    assert_eq!(len1, 1, "first call enqueues downstream");

    // When: second call (simulating redelivery) — should skip transcription
    let mut c2 = conn.clone();
    process(
        transcribe_msg(job_id),
        &client,
        &mut c2,
        dir.path().to_str().unwrap(),
    )
    .await
    .expect("process second call");

    // Then: transcription_result unchanged (no second ASR call)
    let result2: String = conn
        .hget(&job_key, "transcription_result")
        .await
        .expect("hget transcription_result second call");
    assert_eq!(
        result1, result2,
        "transcription_result unchanged on redelivery"
    );

    // Then: downstream still exactly one entry (FanInGate idempotent)
    let len2 = stream_len(&mut conn, Q_ALIGN_MERGE).await;
    assert_eq!(len2, 1, "second call does not duplicate downstream entry");

    cleanup_keys(&mut conn, &[job_key, Q_ALIGN_MERGE.to_string()]).await;
}
