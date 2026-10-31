//! Integration tests for transcribe-worker — primary ASR transcription,
//! fan-in logic, and aggregate result storage.

use async_trait::async_trait;
use redis::aio::ConnectionManager;
use redis::{AsyncCommands, cmd};
use sap_core::types::{JobId, KeytermEntry};
use sap_core::usage::{UsageAccumulator, UsageContext};
use sap_model::asr_primary::{AsrPrimaryClient, PrimaryTranscriptResult, Token, VllmAsrClient};
use sap_queue::messages::{AlignMergeMessage, TranscribeMessage};
use sap_queue::streams::Q_ALIGN_MERGE;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::Mutex;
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

async fn read_stream_messages(
    conn: &mut ConnectionManager,
    stream: &str,
    count: usize,
) -> Vec<AlignMergeMessage> {
    let reply: redis::streams::StreamReadReply = conn
        .xread_options(
            &[stream],
            &["0"],
            &redis::streams::StreamReadOptions::default().count(count),
        )
        .await
        .unwrap();
    let mut msgs = Vec::new();
    for key in &reply.keys {
        for entry in &key.ids {
            let data: Option<String> = entry.get("data");
            if let Some(data) = data
                && let Ok(msg) = serde_json::from_str::<AlignMergeMessage>(&data)
            {
                msgs.push(msg);
            }
        }
    }
    msgs
}

/// Write `segment_count` dummy WAV files and set the preprocess fields in the job
/// hash (segment_count plus per-segment start/end timestamps).
async fn setup_segments(
    conn: &mut ConnectionManager,
    shared_volume: &Path,
    job_id: &JobId,
    segment_count: usize,
) {
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let seg_dir = shared_volume.join(&job_id_str).join("segments");
    std::fs::create_dir_all(&seg_dir).unwrap();
    for n in 0..segment_count {
        let seg_path = seg_dir.join(format!("seg_{n}.wav"));
        write_wav(&seg_path);
    }

    let _: () = cmd("HSET")
        .arg(&job_key)
        .arg("segment_count")
        .arg(segment_count)
        .query_async(conn)
        .await
        .unwrap();

    for n in 0..segment_count {
        let start = n as f64;
        let end = start + 1.0;
        let _: () = cmd("HSET")
            .arg(&job_key)
            .arg(format!("segment:{n}:start"))
            .arg(start)
            .arg(format!("segment:{n}:end"))
            .arg(end)
            .query_async(conn)
            .await
            .unwrap();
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

/// Build an OpenAI-shaped chat completion body for the wiremock ASR mock.
fn openai_body(text: &str, logprobs: &[(&str, f64)]) -> serde_json::Value {
    let logprobs_json: Vec<serde_json::Value> = logprobs
        .iter()
        .map(|(token, lp)| {
            serde_json::json!({
                "token": token,
                "logprob": lp,
                "top_logprobs": [{ "token": token, "logprob": lp }],
            })
        })
        .collect();
    serde_json::json!({
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": [{ "type": "text", "text": text }]
            },
            "logprobs": logprobs_json,
            "finish_reason": "stop",
        }]
    })
}

/// Keyterms/prompt received by one fake ASR call.
type RecordedCall = (Option<Vec<String>>, Option<String>);

/// A stateful fake ASR client that pops one canned result per call and records
/// the keyterms/prompt each call received so tests can assert what reached the
/// model.
struct FakeAsr {
    queue: Mutex<VecDeque<Result<PrimaryTranscriptResult, String>>>,
    calls: Mutex<Vec<RecordedCall>>,
}

impl FakeAsr {
    fn new(results: Vec<Result<PrimaryTranscriptResult, String>>) -> Self {
        Self {
            queue: Mutex::new(results.into()),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn recorded_calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl AsrPrimaryClient for FakeAsr {
    async fn transcribe(
        &self,
        _audio_bytes: &[u8],
        keyterms: Option<&[String]>,
        prompt: Option<&str>,
    ) -> Result<PrimaryTranscriptResult, String> {
        self.calls
            .lock()
            .unwrap()
            .push((keyterms.map(<[String]>::to_vec), prompt.map(str::to_string)));
        self.queue.lock().unwrap().pop_front().unwrap_or_else(|| {
            Ok(PrimaryTranscriptResult {
                text: "default".into(),
                tokens: vec![],
                language: "en".into(),
                confidence: 1.0,
                usage: None,
            })
        })
    }
}

fn result_with(language: &str, text: &str) -> PrimaryTranscriptResult {
    PrimaryTranscriptResult {
        text: text.into(),
        tokens: vec![Token {
            text: "tok".into(),
            confidence: 0.9,
            start: 0.0,
            end: 0.0,
        }],
        language: language.into(),
        confidence: 0.9,
        usage: None,
    }
}

fn transcribe_msg(job_id: JobId) -> TranscribeMessage {
    TranscribeMessage {
        job_id,
        audio_path: "/tmp/test.wav".into(),
        keyterms: None,
        prompt: None,
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    }
}

#[tokio::test]
async fn test_single_segment_transcription_stores_result() {
    // Given: a job with one preprocessed segment and a working ASR mock
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(openai_body(
            "hello world",
            &[("hello", -0.1), (" world", -0.1)],
        )))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let mut conn = get_test_conn().await;
    cleanup_keys(&mut conn, &[job_key.clone(), Q_ALIGN_MERGE.to_string()]).await;
    setup_segments(&mut conn, dir.path(), &job_id, 1).await;

    let client = VllmAsrClient::new(server.uri());

    // When: process the transcribe message
    let mut handler_conn = conn.clone();
    process(
        transcribe_msg(job_id),
        &client,
        &mut handler_conn,
        dir.path().to_str().unwrap(),
    )
    .await
    .expect("process");

    // Then: per-segment text stored
    let text: String = conn
        .hget(&job_key, "segment:0:text")
        .await
        .expect("segment:0:text");
    assert_eq!(text, "hello world");

    // Then: per-segment avg_confidence matches the client-reported confidence
    // (exp(mean logprob) == exp(-0.1)).
    let conf: String = conn
        .hget(&job_key, "segment:0:avg_confidence")
        .await
        .expect("segment:0:avg_confidence");
    let conf: f64 = conf.parse().expect("parse avg_confidence");
    assert!((conf - 0.904_837).abs() < 1e-4, "got {conf}");

    // Then: aggregate transcription_result populated
    let result: String = conn
        .hget(&job_key, "transcription_result")
        .await
        .expect("transcription_result");
    let parsed: serde_json::Value = serde_json::from_str(&result).expect("parse result");
    let segments = parsed["segments"].as_array().expect("segments array");
    assert_eq!(segments.len(), 1);
    assert_eq!(segments[0]["segment_id"], 0);
    assert_eq!(segments[0]["text"], "hello world");
    assert_eq!(segments[0]["language"], "en");
    assert!((segments[0]["start"].as_f64().unwrap() - 0.0).abs() < f64::EPSILON);
    assert!((segments[0]["end"].as_f64().unwrap() - 1.0).abs() < f64::EPSILON);
    assert_eq!(parsed["dominant_language"], "en");

    // Then: transcribe_done set
    let done: Option<String> = conn.hget(&job_key, "transcribe_done").await.unwrap();
    assert_eq!(done.as_deref(), Some("1"));

    cleanup_keys(&mut conn, &[job_key, Q_ALIGN_MERGE.to_string()]).await;
}

#[tokio::test]
async fn test_multiple_segments_distinct_text() {
    // Given: two segments, ASR mock returns a distinct text per call
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(openai_body("first segment", &[("first", -0.1)])),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(openai_body("second segment", &[("second", -0.2)])),
        )
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let mut conn = get_test_conn().await;
    cleanup_keys(&mut conn, &[job_key.clone(), Q_ALIGN_MERGE.to_string()]).await;
    setup_segments(&mut conn, dir.path(), &job_id, 2).await;

    let client = VllmAsrClient::new(server.uri());

    // When: process
    let mut handler_conn = conn.clone();
    process(
        transcribe_msg(job_id),
        &client,
        &mut handler_conn,
        dir.path().to_str().unwrap(),
    )
    .await
    .expect("process");

    // Then: distinct text per segment
    let text0: String = conn.hget(&job_key, "segment:0:text").await.unwrap();
    let text1: String = conn.hget(&job_key, "segment:1:text").await.unwrap();
    assert_eq!(text0, "first segment");
    assert_eq!(text1, "second segment");

    // Then: aggregate has both segments in order
    let result: String = conn.hget(&job_key, "transcription_result").await.unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&result).unwrap();
    let segments = parsed["segments"].as_array().unwrap();
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0]["text"], "first segment");
    assert_eq!(segments[1]["text"], "second segment");

    cleanup_keys(&mut conn, &[job_key, Q_ALIGN_MERGE.to_string()]).await;
}

#[tokio::test]
async fn test_avg_confidence_equals_client_confidence() {
    // Given: ASR mock returns tokens with known logprobs
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(openai_body(
            "confident",
            &[("con", -0.1), ("fi", -0.1), ("dent", -0.1)],
        )))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let mut conn = get_test_conn().await;
    cleanup_keys(&mut conn, &[job_key.clone(), Q_ALIGN_MERGE.to_string()]).await;
    setup_segments(&mut conn, dir.path(), &job_id, 1).await;

    let client = VllmAsrClient::new(server.uri());

    let mut handler_conn = conn.clone();
    process(
        transcribe_msg(job_id),
        &client,
        &mut handler_conn,
        dir.path().to_str().unwrap(),
    )
    .await
    .expect("process");

    // Then: avg_confidence == exp(mean logprob) == exp(-0.1)
    let conf: String = conn
        .hget(&job_key, "segment:0:avg_confidence")
        .await
        .unwrap();
    let conf: f64 = conf.parse().unwrap();
    assert!((conf - 0.904_837).abs() < 1e-4, "got {conf}");

    cleanup_keys(&mut conn, &[job_key, Q_ALIGN_MERGE.to_string()]).await;
}

#[tokio::test]
async fn test_partial_failure_unreadable_segment_not_failed() {
    // Given: three segments, but segment 1's audio file is missing
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(openai_body("ok", &[("ok", -0.1)])))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let mut conn = get_test_conn().await;
    cleanup_keys(&mut conn, &[job_key.clone(), Q_ALIGN_MERGE.to_string()]).await;
    setup_segments(&mut conn, dir.path(), &job_id, 3).await;
    std::fs::remove_file(
        dir.path()
            .join(&job_id_str)
            .join("segments")
            .join("seg_1.wav"),
    )
    .unwrap();

    let client = VllmAsrClient::new(server.uri());

    let mut handler_conn = conn.clone();
    process(
        transcribe_msg(job_id),
        &client,
        &mut handler_conn,
        dir.path().to_str().unwrap(),
    )
    .await
    .expect("process");

    // Then: error recorded for segment 1, success for segments 0 and 2
    let err1: Option<String> = conn.hget(&job_key, "segment:1:error").await.unwrap();
    assert!(err1.is_some(), "segment:1:error should be set");
    let text0: String = conn.hget(&job_key, "segment:0:text").await.unwrap();
    assert_eq!(text0, "ok");
    let text2: String = conn.hget(&job_key, "segment:2:text").await.unwrap();
    assert_eq!(text2, "ok");

    // Then: job not failed
    let status: Option<String> = conn.hget(&job_key, "status").await.unwrap();
    assert_ne!(status.as_deref(), Some("failed"));

    // Then: transcribe_done still set (job proceeded to fan-in)
    let done: Option<String> = conn.hget(&job_key, "transcribe_done").await.unwrap();
    assert_eq!(done.as_deref(), Some("1"));

    // Then: aggregate contains only the two successful segments
    let result: String = conn.hget(&job_key, "transcription_result").await.unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&result).unwrap();
    let segments = parsed["segments"].as_array().unwrap();
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0]["segment_id"], 0);
    assert_eq!(segments[1]["segment_id"], 2);

    cleanup_keys(&mut conn, &[job_key, Q_ALIGN_MERGE.to_string()]).await;
}

#[tokio::test]
async fn test_all_segments_failed_marks_job_failed() {
    // Given: ASR always returns 500, diarize already done
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let mut conn = get_test_conn().await;
    cleanup_keys(&mut conn, &[job_key.clone(), Q_ALIGN_MERGE.to_string()]).await;
    setup_segments(&mut conn, dir.path(), &job_id, 2).await;

    // Pre-set diarize_done so fan-in triggers downstream despite the failure.
    let _: () = cmd("HSET")
        .arg(&job_key)
        .arg("diarize_done")
        .arg("1")
        .query_async(&mut conn)
        .await
        .unwrap();

    let client = VllmAsrClient::new(server.uri());

    let mut handler_conn = conn.clone();
    process(
        transcribe_msg(job_id),
        &client,
        &mut handler_conn,
        dir.path().to_str().unwrap(),
    )
    .await
    .expect("process");

    // Then: status failed
    let status: Option<String> = conn.hget(&job_key, "status").await.unwrap();
    assert_eq!(status.as_deref(), Some("failed"));

    // Then: fan-in still ran (downstream enqueued despite all segments failing)
    let len = stream_len(&mut conn, Q_ALIGN_MERGE).await;
    assert_eq!(
        len, 1,
        "fan-in still enqueues downstream when all segments fail"
    );

    // Then: transcribe_done set (stage not stuck for redelivery)
    let done: Option<String> = conn.hget(&job_key, "transcribe_done").await.unwrap();
    assert_eq!(done.as_deref(), Some("1"));

    cleanup_keys(&mut conn, &[job_key, Q_ALIGN_MERGE.to_string()]).await;
}

#[tokio::test]
async fn test_fanin_diarize_first_then_transcribe_triggers_once() {
    // Given: diarize already completed (diarize_done = "1")
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(openai_body("hello", &[("hello", -0.1)])),
        )
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let mut conn = get_test_conn().await;
    cleanup_keys(&mut conn, &[job_key.clone(), Q_ALIGN_MERGE.to_string()]).await;
    setup_segments(&mut conn, dir.path(), &job_id, 1).await;

    let _: () = cmd("HSET")
        .arg(&job_key)
        .arg("diarize_done")
        .arg("1")
        .query_async(&mut conn)
        .await
        .unwrap();

    let client = VllmAsrClient::new(server.uri());

    // When: process
    let mut handler_conn = conn.clone();
    process(
        transcribe_msg(job_id),
        &client,
        &mut handler_conn,
        dir.path().to_str().unwrap(),
    )
    .await
    .expect("process");

    // Then: exactly one downstream entry
    let len = stream_len(&mut conn, Q_ALIGN_MERGE).await;
    assert_eq!(len, 1, "exactly one downstream entry expected, got {len}");

    let msgs = read_stream_messages(&mut conn, Q_ALIGN_MERGE, 1).await;
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].job_id, job_id);

    cleanup_keys(&mut conn, &[job_key, Q_ALIGN_MERGE.to_string()]).await;
}

#[tokio::test]
async fn test_fanin_transcribe_first_then_diarize_triggers_once() {
    // Given: transcribe runs first (diarize not done yet)
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(openai_body("hello", &[("hello", -0.1)])),
        )
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let mut conn = get_test_conn().await;
    cleanup_keys(&mut conn, &[job_key.clone(), Q_ALIGN_MERGE.to_string()]).await;
    setup_segments(&mut conn, dir.path(), &job_id, 1).await;

    let client = VllmAsrClient::new(server.uri());

    // When: transcribe handler runs (diarize not done)
    let mut handler_conn = conn.clone();
    process(
        transcribe_msg(job_id),
        &client,
        &mut handler_conn,
        dir.path().to_str().unwrap(),
    )
    .await
    .expect("process");

    // Then: no downstream message yet
    let len = stream_len(&mut conn, Q_ALIGN_MERGE).await;
    assert_eq!(len, 0, "no downstream entry before diarize completes");

    // When: simulate diarize completing via FanInGate
    let mut gate = sap_redis::fanin::FanInGate::new(conn.clone());
    let triggered = gate
        .check_and_enqueue(
            &job_id_str,
            "diarize",
            &UsageContext::default(),
            &UsageAccumulator::default(),
            &["diarize", "transcribe"],
            Q_ALIGN_MERGE,
        )
        .await
        .expect("fanin diarize");
    assert!(triggered, "diarize should trigger downstream");

    // Then: exactly one downstream entry
    let len = stream_len(&mut conn, Q_ALIGN_MERGE).await;
    assert_eq!(len, 1, "exactly one downstream entry after both complete");

    let msgs = read_stream_messages(&mut conn, Q_ALIGN_MERGE, 1).await;
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].job_id, job_id);

    cleanup_keys(&mut conn, &[job_key, Q_ALIGN_MERGE.to_string()]).await;
}

#[tokio::test]
async fn test_dominant_language_most_common() {
    // Given: four segments, ASR returns en, en, en, fr via a fake client
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let fake = FakeAsr::new(vec![
        Ok(result_with("en", "one")),
        Ok(result_with("en", "two")),
        Ok(result_with("en", "three")),
        Ok(result_with("fr", "quatre")),
    ]);

    let dir = tempfile::tempdir().unwrap();
    let mut conn = get_test_conn().await;
    cleanup_keys(&mut conn, &[job_key.clone(), Q_ALIGN_MERGE.to_string()]).await;
    setup_segments(&mut conn, dir.path(), &job_id, 4).await;

    let mut handler_conn = conn.clone();
    process(
        transcribe_msg(job_id),
        &fake,
        &mut handler_conn,
        dir.path().to_str().unwrap(),
    )
    .await
    .expect("process");

    // Then: dominant language is en (3 en vs 1 fr)
    let result: String = conn.hget(&job_key, "transcription_result").await.unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&result).unwrap();
    assert_eq!(parsed["dominant_language"], "en");
    assert_eq!(parsed["segments"].as_array().unwrap().len(), 4);

    cleanup_keys(&mut conn, &[job_key, Q_ALIGN_MERGE.to_string()]).await;
}

#[tokio::test]
async fn test_prompt_and_grouped_keyterms_reach_the_model_call() {
    // Given: one segment and a fake that records each call's keyterms/prompt
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let fake = FakeAsr::new(vec![Ok(result_with("en", "done"))]);

    let dir = tempfile::tempdir().unwrap();
    let mut conn = get_test_conn().await;
    cleanup_keys(&mut conn, &[job_key.clone(), Q_ALIGN_MERGE.to_string()]).await;
    setup_segments(&mut conn, dir.path(), &job_id, 1).await;

    let msg = TranscribeMessage {
        job_id,
        audio_path: "/tmp/test.wav".into(),
        keyterms: Some(vec![
            KeytermEntry::Group {
                keys: vec!["CBT".into(), "cognitive behavioural therapy".into()],
            },
            KeytermEntry::Plain("AGI".into()),
        ]),
        prompt: Some("A therapy session review.".into()),
        usage_context: UsageContext::default(),
        usage: UsageAccumulator::default(),
    };

    // When: process the message
    let mut handler_conn = conn.clone();
    process(msg, &fake, &mut handler_conn, dir.path().to_str().unwrap())
        .await
        .expect("process");

    // Then: the model call received the expanded biasing list — group canonical
    // first, then the other variant, then the plain entry — and the prompt.
    let calls = fake.recorded_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].0,
        Some(vec![
            "cognitive behavioural therapy".to_string(),
            "CBT".to_string(),
            "AGI".to_string(),
        ])
    );
    assert_eq!(calls[0].1.as_deref(), Some("A therapy session review."));

    cleanup_keys(&mut conn, &[job_key, Q_ALIGN_MERGE.to_string()]).await;
}

#[tokio::test]
async fn test_dominant_language_tie_breaks_first_encountered() {
    // Given: two segments with equal language counts (en then fr)
    let job_id = JobId::new();
    let job_id_str = job_id.to_string();
    let job_key = format!("job:{job_id_str}");

    let fake = FakeAsr::new(vec![
        Ok(result_with("en", "one")),
        Ok(result_with("fr", "deux")),
    ]);

    let dir = tempfile::tempdir().unwrap();
    let mut conn = get_test_conn().await;
    cleanup_keys(&mut conn, &[job_key.clone(), Q_ALIGN_MERGE.to_string()]).await;
    setup_segments(&mut conn, dir.path(), &job_id, 2).await;

    let mut handler_conn = conn.clone();
    process(
        transcribe_msg(job_id),
        &fake,
        &mut handler_conn,
        dir.path().to_str().unwrap(),
    )
    .await
    .expect("process");

    // Then: first-encountered language wins the tie
    let result: String = conn.hget(&job_key, "transcription_result").await.unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&result).unwrap();
    assert_eq!(parsed["dominant_language"], "en");

    cleanup_keys(&mut conn, &[job_key, Q_ALIGN_MERGE.to_string()]).await;
}
