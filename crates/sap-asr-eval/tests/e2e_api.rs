//! Integration tests for the end-to-end evaluation API client against an in-process fake server.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use sap_asr_eval::e2e::{E2eConfig, E2eMargins, RecordingOutcome, run_e2e};
use sap_asr_eval::manifest::{
    Access, AllowedUse, AudioSource, AudioVariant, Corpus, ExcludedItems, Item, License, Origin,
    Reference, ReferenceKind, Segment, Source, Split, Tags,
};
use sap_asr_eval::runner::{EvaluationMode, LanguageMode, ModelConfig, ModelKind, RunnerConfig};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Good,
    TimingBad,
    WrongWords,
    Empty,
}

struct FakeRecording {
    source: String,
    status: String,
    transcript: Option<Value>,
    media_type: String,
    has_keyterms: bool,
}

struct FakeState {
    recordings: Mutex<BTreeMap<String, FakeRecording>>,
    sessions: Mutex<BTreeMap<String, String>>,
    speakers: Mutex<Vec<(String, String)>>,
    deleted_recordings: Mutex<Vec<String>>,
    deleted_speakers: Mutex<Vec<String>>,
    upload_chunks: Mutex<usize>,
    live_connections: Mutex<usize>,
    health_ok: AtomicBool,
    fail_job: AtomicBool,
    missing_audio: AtomicBool,
    fail_without_keyterms: AtomicBool,
    mode: Mutex<Mode>,
}

impl FakeState {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            recordings: Mutex::new(BTreeMap::new()),
            sessions: Mutex::new(BTreeMap::new()),
            speakers: Mutex::new(Vec::new()),
            deleted_recordings: Mutex::new(Vec::new()),
            deleted_speakers: Mutex::new(Vec::new()),
            upload_chunks: Mutex::new(0),
            live_connections: Mutex::new(0),
            health_ok: AtomicBool::new(true),
            fail_job: AtomicBool::new(false),
            missing_audio: AtomicBool::new(false),
            fail_without_keyterms: AtomicBool::new(false),
            mode: Mutex::new(Mode::Good),
        })
    }
}

fn header_u64(bytes: &[u8], start: usize) -> u64 {
    u64::from_be_bytes(bytes[start..start + 8].try_into().unwrap())
}

fn header_u32(bytes: &[u8], start: usize) -> u32 {
    u32::from_be_bytes(bytes[start..start + 4].try_into().unwrap())
}

fn check_chunk_header(bytes: &[u8]) -> Option<u64> {
    if bytes.len() < 48 {
        return None;
    }
    let length = usize::try_from(header_u32(bytes, 12)).ok()?;
    if bytes.len() != 48 + length {
        return None;
    }
    let expected: [u8; 32] = bytes[16..48].try_into().ok()?;
    if Sha256::digest(&bytes[48..]).as_slice() != expected {
        return None;
    }
    Some(header_u64(bytes, 4))
}

fn transcript_value(state: &FakeState, media_type: &str) -> Value {
    let mode = *state.mode.lock().unwrap();
    transcript_value_with_mode(state, media_type, mode)
}

fn transcript_value_with_mode(state: &FakeState, media_type: &str, mode: Mode) -> Value {
    let speakers: Vec<String> = state
        .speakers
        .lock()
        .unwrap()
        .iter()
        .map(|(_, external)| external.clone())
        .collect();
    let external_a = speakers.first().cloned();
    let external_b = speakers.get(1).cloned();
    let (text_a, text_b, start_a, end_a, start_b, end_b) = match mode {
        Mode::Good => ("hello", "world", 0, 1_000, 1_000, 2_000),
        Mode::TimingBad => ("hello", "world", 500, 700, 100, 200),
        Mode::WrongWords => ("hello", "wrong", 0, 1_000, 1_000, 2_000),
        Mode::Empty => ("", "", 0, 0, 0, 0),
    };
    let mut utterances = Vec::new();
    if mode != Mode::Empty {
        utterances.push(json!({
            "id": Uuid::new_v4(),
            "start_ms": start_a,
            "end_ms": end_a,
            "text": text_a,
            "speaker": {"id": "speaker_00", "external_id": external_a, "name": null},
            "words": []
        }));
        utterances.push(json!({
            "id": Uuid::new_v4(),
            "start_ms": start_b,
            "end_ms": end_b,
            "text": text_b,
            "speaker": {"id": "speaker_01", "external_id": external_b, "name": null},
            "words": []
        }));
    }
    json!({
        "status": "final",
        "language": "en",
        "utterances": utterances,
        "media_type": media_type,
    })
}

async fn health(State(state): State<Arc<FakeState>>) -> Response {
    if state.health_ok.load(Ordering::Relaxed) {
        (StatusCode::OK, "ok").into_response()
    } else {
        StatusCode::SERVICE_UNAVAILABLE.into_response()
    }
}

async fn model_health(State(state): State<Arc<FakeState>>, Path(_name): Path<String>) -> Response {
    health(State(state)).await
}

async fn list_recordings() -> Json<Value> {
    Json(json!({"items": [], "next_cursor": null}))
}

#[derive(serde::Deserialize)]
struct CreateRecording {
    source: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    media_type: Option<String>,
    #[serde(default)]
    policy: Option<Value>,
}

async fn create_recording(
    State(state): State<Arc<FakeState>>,
    Json(request): Json<CreateRecording>,
) -> Json<Value> {
    let id = Uuid::new_v4().to_string();
    let has_keyterms = request
        .policy
        .as_ref()
        .and_then(|policy| policy.get("keyterms"))
        .is_some_and(|value| !value.is_null());
    let recording = FakeRecording {
        source: request.source.clone(),
        status: "uploading".into(),
        transcript: None,
        media_type: request.media_type.unwrap_or_else(|| "audio/wav".into()),
        has_keyterms,
    };
    state
        .recordings
        .lock()
        .unwrap()
        .insert(id.clone(), recording);
    Json(json!({
        "id": id,
        "source": request.source,
        "title": request.title,
        "status": "uploading",
        "chunk_url": format!("/v1/recordings/{id}/chunks"),
        "finalize_url": format!("/v1/recordings/{id}/finalize"),
    }))
}

async fn upload_chunk(
    State(state): State<Arc<FakeState>>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let Some(sequence) = check_chunk_header(&body) else {
        return (StatusCode::BAD_REQUEST, "bad chunk").into_response();
    };
    if !state.recordings.lock().unwrap().contains_key(&id) {
        return StatusCode::NOT_FOUND.into_response();
    }
    *state.upload_chunks.lock().unwrap() += 1;
    Json(json!({
        "type": "chunk_ack",
        "sequence_index": sequence,
        "watermark": sequence + 1,
    }))
    .into_response()
}

async fn finalize_recording(
    State(state): State<Arc<FakeState>>,
    Path(id): Path<String>,
) -> Response {
    let mut recordings = state.recordings.lock().unwrap();
    let Some(recording) = recordings.get_mut(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if state.fail_job.load(Ordering::Relaxed) {
        recording.status = "failed".into();
    } else {
        let mode = if state.fail_without_keyterms.load(Ordering::Relaxed) && !recording.has_keyterms
        {
            Mode::WrongWords
        } else {
            *state.mode.lock().unwrap()
        };
        let transcript = transcript_value_with_mode(&state, &recording.media_type, mode);
        recording.transcript = Some(transcript);
        recording.status = "ready".into();
    }
    Json(json!({"job_ids": [Uuid::new_v4()]})).into_response()
}

async fn get_recording(State(state): State<Arc<FakeState>>, Path(id): Path<String>) -> Response {
    let recordings = state.recordings.lock().unwrap();
    let Some(recording) = recordings.get(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let part = if recording.status == "failed" {
        json!({
            "stream_id": 0,
            "channel_index": 0,
            "status": "failed",
            "audio_id": Uuid::new_v4(),
            "job_status": "failed",
        })
    } else {
        json!({
            "stream_id": 0,
            "channel_index": 0,
            "status": recording.status,
            "audio_id": Uuid::new_v4(),
            "job_status": "succeeded",
            "transcript": recording.transcript,
        })
    };
    Json(json!({
        "id": id,
        "source": recording.source,
        "status": recording.status,
        "parts": [part],
    }))
    .into_response()
}

async fn get_transcript(State(state): State<Arc<FakeState>>, Path(id): Path<String>) -> Response {
    let recordings = state.recordings.lock().unwrap();
    let Some(recording) = recordings.get(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let parts = match &recording.transcript {
        Some(transcript) => vec![json!({
            "stream_id": 0,
            "channel_index": 0,
            "status": "ready",
            "revision": 1,
            "transcript": transcript,
        })],
        None => Vec::new(),
    };
    Json(json!({
        "recording_id": id,
        "status": recording.status,
        "parts": parts,
    }))
    .into_response()
}

async fn get_audio(
    State(state): State<Arc<FakeState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if state.missing_audio.load(Ordering::Relaxed) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !state.recordings.lock().unwrap().contains_key(&id) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let partial = headers.contains_key("range");
    let status = if partial {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    (status, vec![0_u8; 4]).into_response()
}

async fn delete_recording(
    State(state): State<Arc<FakeState>>,
    Path(id): Path<String>,
) -> StatusCode {
    state.recordings.lock().unwrap().remove(&id);
    state.deleted_recordings.lock().unwrap().push(id);
    StatusCode::NO_CONTENT
}

async fn create_session(State(state): State<Arc<FakeState>>) -> Json<Value> {
    let session_id = Uuid::new_v4().to_string();
    let recording_id = Uuid::new_v4().to_string();
    state.recordings.lock().unwrap().insert(
        recording_id.clone(),
        FakeRecording {
            source: "live".into(),
            status: "recording".into(),
            transcript: None,
            media_type: "audio/wav".into(),
            has_keyterms: false,
        },
    );
    state
        .sessions
        .lock()
        .unwrap()
        .insert(session_id.clone(), recording_id.clone());
    Json(json!({
        "id": session_id,
        "recording_id": recording_id,
        "stream_url": format!("/v1/recordings/{recording_id}/stream"),
        "session_stream_url": format!("/v1/sessions/{session_id}/stream"),
    }))
}

async fn session_stream(
    State(state): State<Arc<FakeState>>,
    Path(session_id): Path<String>,
    upgrade: WebSocketUpgrade,
) -> Response {
    upgrade
        .on_upgrade(move |socket| serve_session(socket, state, session_id))
        .into_response()
}

async fn serve_session(mut socket: WebSocket, state: Arc<FakeState>, session_id: String) {
    *state.live_connections.lock().unwrap() += 1;
    let _ = socket
        .send(Message::Text(
            json!({"type": "snapshot", "recording": {}})
                .to_string()
                .into(),
        ))
        .await;
    loop {
        let Some(Ok(message)) = socket.recv().await else {
            break;
        };
        match message {
            Message::Binary(bytes) => {
                if let Some(sequence) = check_chunk_header(&bytes) {
                    let _ = socket
                        .send(Message::Text(
                            json!({
                                "type": "chunk_ack",
                                "sequence_index": sequence,
                                "watermark": sequence + 1,
                            })
                            .to_string()
                            .into(),
                        ))
                        .await;
                }
            }
            Message::Text(text) => {
                let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                if value["type"] == "close" {
                    let recording_id = state.sessions.lock().unwrap().get(&session_id).cloned();
                    if let Some(recording_id) = recording_id {
                        let mut recordings = state.recordings.lock().unwrap();
                        if let Some(recording) = recordings.get_mut(&recording_id) {
                            if state.fail_job.load(Ordering::Relaxed) {
                                recording.status = "failed".into();
                            } else {
                                recording.transcript =
                                    Some(transcript_value(&state, &recording.media_type));
                                recording.status = "ready".into();
                            }
                        }
                    }
                    let _ = socket
                        .send(Message::Text(json!({"type": "closed"}).to_string().into()))
                        .await;
                    break;
                }
            }
            _ => {}
        }
    }
}

async fn create_speaker(
    State(state): State<Arc<FakeState>>,
    Json(request): Json<Value>,
) -> Json<Value> {
    let id = Uuid::new_v4().to_string();
    let external = request["external_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    state
        .speakers
        .lock()
        .unwrap()
        .push((id.clone(), external.clone()));
    Json(json!({"id": id, "external_id": external}))
}

async fn add_sample(
    State(state): State<Arc<FakeState>>,
    Path(id): Path<String>,
    _body: Bytes,
) -> Response {
    if !state
        .speakers
        .lock()
        .unwrap()
        .iter()
        .any(|(speaker, _)| speaker == &id)
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(json!({"id": Uuid::new_v4(), "audio_id": Uuid::new_v4()})).into_response()
}

async fn delete_speaker(State(state): State<Arc<FakeState>>, Path(id): Path<String>) -> StatusCode {
    state
        .speakers
        .lock()
        .unwrap()
        .retain(|(speaker, _)| speaker != &id);
    state.deleted_speakers.lock().unwrap().push(id);
    StatusCode::NO_CONTENT
}

async fn spawn_server(state: Arc<FakeState>) -> String {
    let app = Router::new()
        .route("/health", get(health))
        .route("/models/{name}/health", get(model_health))
        .route(
            "/v1/recordings",
            get(list_recordings).post(create_recording),
        )
        .route(
            "/v1/recordings/{id}",
            get(get_recording).delete(delete_recording),
        )
        .route("/v1/recordings/{id}/chunks", post(upload_chunk))
        .route("/v1/recordings/{id}/finalize", post(finalize_recording))
        .route("/v1/recordings/{id}/transcript", get(get_transcript))
        .route("/v1/recordings/{id}/audio", get(get_audio))
        .route("/v1/sessions", post(create_session))
        .route("/v1/sessions/{id}/stream", get(session_stream))
        .route("/v1/speakers", post(create_speaker))
        .route("/v1/speakers/{id}", delete(delete_speaker))
        .route("/v1/speakers/{id}/samples", post(add_sample))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{address}")
}

async fn spawn_postgres_probe() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            drop(stream);
        }
    });
    format!("postgres://sap:sap@{}:{}/sap", address.ip(), address.port())
}

fn wav_bytes() -> Vec<u8> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut bytes = Vec::new();
    {
        let mut writer = hound::WavWriter::new(std::io::Cursor::new(&mut bytes), spec).unwrap();
        for index in 0..32_000 {
            writer.write_sample((index % 100) as i16).unwrap();
        }
        writer.finalize().unwrap();
    }
    bytes
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut encoded = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

fn make_corpus(directory: &std::path::Path) -> Corpus {
    let audio = wav_bytes();
    std::fs::create_dir_all(directory.join("audio")).unwrap();
    std::fs::write(directory.join("audio/one.wav"), &audio).unwrap();
    std::fs::write(directory.join("audio/one.webm"), &audio).unwrap();
    let checksum = sha256_hex(&audio);
    Corpus {
        schema: 1,
        version: "e2e-test".into(),
        sources: BTreeMap::new(),
        items: vec![Item {
            id: "one".into(),
            domain: "meetings".into(),
            session: "s1".into(),
            split: Split::Test,
            access: Access::Restricted,
            origin: Origin::Natural,
            source_id: None,
            allowed_uses: None,
            speaker_count: Some(2),
            tags: Tags {
                length: Some("short".into()),
                ..Tags::default()
            },
            audio: AudioSource {
                path: "audio/one.wav".into(),
                url: None,
                sha256: checksum.clone(),
                variants: BTreeMap::from([(
                    "webm_opus".into(),
                    AudioVariant {
                        path: "audio/one.webm".into(),
                        url: None,
                        sha256: checksum,
                        format: Some("webm_opus".into()),
                        sample_rate_hz: None,
                    },
                )]),
            },
            source: None,
            license: License {
                spdx: "LicenseRef-test".into(),
                url: String::new(),
                attribution: String::new(),
            },
            reference: Reference {
                kind: ReferenceKind::HumanVerified,
                segments: vec![
                    Segment {
                        language: "en".into(),
                        text: "hello".into(),
                        speaker: Some("A".into()),
                        start_ms: Some(0),
                        end_ms: Some(1_000),
                        words: None,
                    },
                    Segment {
                        language: "en".into(),
                        text: "world".into(),
                        speaker: Some("B".into()),
                        start_ms: Some(1_000),
                        end_ms: Some(2_000),
                        words: None,
                    },
                ],
                file: None,
            },

            keyterms: None,
        }],
        coverage: None,
        subsets: BTreeMap::from([("quick".into(), vec!["one".into()])]),
    }
}

fn runner(server: &str) -> RunnerConfig {
    RunnerConfig {
        window_ms: 30_000,
        settings: json!({"end_to_end_test": true}),
        stage: sap_asr_eval::runner::ModelStage::Asr,
        mode: EvaluationMode::Consensus,
        language_mode: LanguageMode::Given,
        models: vec![ModelConfig {
            name: "test".into(),
            kind: ModelKind::Secondary,
            version: "1".into(),
            url: server.into(),
            weight: 1.0,
            languages: None,
            manifest: None,
        }],

        keyterms: sap_asr_eval::keyterms::KeytermEvaluationPolicy::default(),
    }
}

fn config(server: &str, database: &str) -> E2eConfig {
    E2eConfig {
        server_url: server.into(),
        database_url: database.into(),
        margins: E2eMargins::default(),
        poll_interval: Duration::from_millis(10),
        timeout: Duration::from_secs(5),
        chunk_bytes: 4096,
        ..E2eConfig::default()
    }
}

#[tokio::test]
async fn e2e_runs_upload_live_webm_and_speaker_matching_then_cleans_up() {
    let state = FakeState::new();
    let server = spawn_server(Arc::clone(&state)).await;
    let database = spawn_postgres_probe().await;
    let directory = tempfile::tempdir().unwrap();
    let corpus = make_corpus(directory.path());
    let outcome = run_e2e(
        &corpus,
        directory.path(),
        &runner(&server),
        &config(&server, &database),
        None,
        |_| Ok(()),
    )
    .await
    .unwrap();
    assert_eq!(outcome.report.failures(), Vec::new());
    assert!(
        outcome
            .report
            .render_text()
            .contains("End-to-end evaluation passed"),
        "{}",
        outcome.report.render_text()
    );
    let transports: Vec<&str> = outcome
        .report
        .recordings
        .iter()
        .map(|recording| recording.transport.as_str())
        .collect();
    assert!(transports.contains(&"upload"), "{transports:?}");
    assert!(transports.contains(&"live"), "{transports:?}");
    assert!(transports.contains(&"upload_variant"), "{transports:?}");
    assert!(transports.contains(&"speaker_match"), "{transports:?}");
    assert!(
        outcome
            .report
            .recordings
            .iter()
            .all(|recording| recording.outcome == RecordingOutcome::Passed),
        "{:?}",
        outcome.report.render_text()
    );
    let system = outcome.run.systems.get("consensus").unwrap();
    assert_eq!(system["one"].transcript.as_deref(), Some("hello world"));
    let report = sap_asr_eval::report::report(&corpus, &outcome.run, None, 0.0).unwrap();
    assert!(report.render_text().contains("meetings/en: 0.00%"));

    assert_eq!(*state.live_connections.lock().unwrap(), 1);
    assert_eq!(state.recordings.lock().unwrap().len(), 0);
    assert_eq!(state.speakers.lock().unwrap().len(), 0);
    assert_eq!(state.deleted_recordings.lock().unwrap().len(), 4);
    assert_eq!(state.deleted_speakers.lock().unwrap().len(), 2);
    assert!(*state.upload_chunks.lock().unwrap() >= 3);
}

#[tokio::test]
async fn e2e_reports_timing_failures_but_still_cleans_up() {
    let state = FakeState::new();
    *state.mode.lock().unwrap() = Mode::TimingBad;
    let server = spawn_server(Arc::clone(&state)).await;
    let database = spawn_postgres_probe().await;
    let directory = tempfile::tempdir().unwrap();
    let corpus = make_corpus(directory.path());
    let outcome = run_e2e(
        &corpus,
        directory.path(),
        &runner(&server),
        &config(&server, &database),
        None,
        |_| Ok(()),
    )
    .await
    .unwrap();
    assert!(!outcome.report.failures().is_empty());
    let text = outcome.report.render_text();
    assert!(text.contains("one [upload] at timing:"), "{text}");
    assert!(outcome.report.cleanup_failures.is_empty());
    assert_eq!(state.recordings.lock().unwrap().len(), 0);
    assert_eq!(state.speakers.lock().unwrap().len(), 0);
    assert!(!state.deleted_recordings.lock().unwrap().is_empty());
    assert!(!state.deleted_speakers.lock().unwrap().is_empty());
}

#[tokio::test]
async fn e2e_reports_failed_jobs_with_the_failed_stage() {
    let state = FakeState::new();
    state.fail_job.store(true, Ordering::Relaxed);
    let server = spawn_server(Arc::clone(&state)).await;
    let database = spawn_postgres_probe().await;
    let directory = tempfile::tempdir().unwrap();
    let corpus = make_corpus(directory.path());
    let outcome = run_e2e(
        &corpus,
        directory.path(),
        &runner(&server),
        &config(&server, &database),
        None,
        |_| Ok(()),
    )
    .await
    .unwrap();
    let text = outcome.report.render_text();
    assert!(text.contains("one [upload] at transcription:"), "{text}");
    assert_eq!(outcome.report.failures().len(), 4);
}

#[tokio::test]
async fn e2e_fails_missing_audio_and_empty_transcripts() {
    let state = FakeState::new();
    state.missing_audio.store(true, Ordering::Relaxed);
    let server = spawn_server(Arc::clone(&state)).await;
    let database = spawn_postgres_probe().await;
    let directory = tempfile::tempdir().unwrap();
    let corpus = make_corpus(directory.path());
    let outcome = run_e2e(
        &corpus,
        directory.path(),
        &runner(&server),
        &config(&server, &database),
        None,
        |_| Ok(()),
    )
    .await
    .unwrap();
    let text = outcome.report.render_text();
    assert!(
        text.contains("one [upload] at readback: missing audio"),
        "{text}"
    );

    *state.mode.lock().unwrap() = Mode::Empty;
    state.missing_audio.store(false, Ordering::Relaxed);
    let directory = tempfile::tempdir().unwrap();
    let corpus = make_corpus(directory.path());
    let outcome = run_e2e(
        &corpus,
        directory.path(),
        &runner(&server),
        &config(&server, &database),
        None,
        |_| Ok(()),
    )
    .await
    .unwrap();
    let text = outcome.report.render_text();
    assert!(
        text.contains("one [upload] at transcription: empty transcript"),
        "{text}"
    );
}

#[tokio::test]
async fn readiness_failure_does_not_create_test_data() {
    let state = FakeState::new();
    state.health_ok.store(false, Ordering::Relaxed);
    let server = spawn_server(Arc::clone(&state)).await;
    let database = spawn_postgres_probe().await;
    let directory = tempfile::tempdir().unwrap();
    let corpus = make_corpus(directory.path());
    let error = run_e2e(
        &corpus,
        directory.path(),
        &runner(&server),
        &config(&server, &database),
        None,
        |_| Ok(()),
    )
    .await
    .unwrap_err();
    assert!(error.contains("readiness failed"), "{error}");
    assert!(error.contains("sap-server health"), "{error}");
    assert!(error.contains("model test health"), "{error}");
    assert!(state.deleted_recordings.lock().unwrap().is_empty());

    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_url = format!("postgres://sap:sap@{}/sap", closed.local_addr().unwrap());
    drop(closed);
    state.health_ok.store(true, Ordering::Relaxed);
    let error = run_e2e(
        &corpus,
        directory.path(),
        &runner(&server),
        &config(&server, &closed_url),
        None,
        |_| Ok(()),
    )
    .await
    .unwrap_err();
    assert!(error.contains("postgres"), "{error}");
}

#[tokio::test]
async fn e2e_cli_matches_filters_reports_and_exit_codes() {
    let state = FakeState::new();
    let server = spawn_server(Arc::clone(&state)).await;
    let database = spawn_postgres_probe().await;
    let directory = tempfile::tempdir().unwrap();
    let corpus_path = directory.path().join("corpus.json");
    let models_path = directory.path().join("models.json");
    let run_path = directory.path().join("run.json");
    let report_path = directory.path().join("e2e-report.json");
    let corpus = make_corpus(directory.path());
    std::fs::write(&corpus_path, serde_json::to_vec(&corpus).unwrap()).unwrap();
    std::fs::write(
        &models_path,
        serde_json::to_vec(&json!({
            "models": [{
                "name": "test",
                "kind": "onnx_asr",
                "version": "1",
                "url": server,
                "weight": 1.0
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let args = vec![
        "e2e".to_owned(),
        "--corpus".into(),
        corpus_path.display().to_string(),
        "--data-dir".into(),
        directory.path().display().to_string(),
        "--models".into(),
        models_path.display().to_string(),
        "--server-url".into(),
        server.clone(),
        "--database-url".into(),
        database.clone(),
        "--output".into(),
        run_path.display().to_string(),
        "--report-output".into(),
        report_path.display().to_string(),
        "--quick".into(),
        "--language".into(),
        "en".into(),
        "--poll-interval-ms".into(),
        "10".into(),
        "--timeout-seconds".into(),
        "5".into(),
        "--hardware".into(),
        "NVIDIA RTX 4090 24GB, driver 550".into(),
    ];
    let output = sap_asr_eval::cli::execute(&args).await.unwrap();
    assert!(output.contains("End-to-end evaluation passed"), "{output}");
    assert!(run_path.exists());
    assert!(report_path.exists());
    let run_json: Value = serde_json::from_slice(&std::fs::read(&run_path).unwrap()).unwrap();
    assert_eq!(run_json["hardware"], "NVIDIA RTX 4090 24GB, driver 550");
    let report_json: Value = serde_json::from_slice(&std::fs::read(&report_path).unwrap()).unwrap();
    assert!(
        report_json["recordings"]
            .as_array()
            .unwrap()
            .iter()
            .all(|recording| recording["outcome"] == "passed")
    );

    let rendered = sap_asr_eval::cli::execute(&[
        "report".into(),
        "--corpus".into(),
        corpus_path.display().to_string(),
        "--run".into(),
        run_path.display().to_string(),
        "--split".into(),
        "all".into(),
    ])
    .await
    .unwrap();
    assert!(rendered.contains("meetings/en: 0.00%"), "{rendered}");

    *state.mode.lock().unwrap() = Mode::TimingBad;
    let failed_run_path = directory.path().join("failed-run.json");
    let mut failed_args = args.clone();
    let output_index = failed_args
        .iter()
        .position(|argument| argument == "--output")
        .unwrap();
    failed_args[output_index + 1] = failed_run_path.display().to_string();
    let error = sap_asr_eval::cli::execute(&failed_args).await.unwrap_err();
    assert!(error.contains("one [upload] at timing:"), "{error}");
    assert!(failed_run_path.exists());
    assert_eq!(state.recordings.lock().unwrap().len(), 0);
    assert_eq!(state.speakers.lock().unwrap().len(), 0);
}

#[tokio::test]
async fn e2e_filters_evaluation_uses_and_supports_strict() {
    let directory = tempfile::tempdir().unwrap();
    let corpus_path = directory.path().join("corpus.json");
    let models_path = directory.path().join("models.json");
    let run_path = directory.path().join("run.json");
    let mut corpus = make_corpus(directory.path());
    corpus.schema = 2;
    corpus.sources = BTreeMap::from([(
        "tuning_only".into(),
        Source {
            allowed_uses: vec![AllowedUse::Tuning],
        },
    )]);
    corpus.items[0].source_id = Some("tuning_only".into());
    std::fs::write(&corpus_path, serde_json::to_vec(&corpus).unwrap()).unwrap();
    std::fs::write(
        &models_path,
        serde_json::to_vec(&json!({
            "models": [{
                "name": "test",
                "kind": "onnx_asr",
                "version": "1",
                "url": "http://127.0.0.1:1",
                "weight": 1.0
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let args = vec![
        "e2e".to_owned(),
        "--corpus".into(),
        corpus_path.display().to_string(),
        "--data-dir".into(),
        directory.path().display().to_string(),
        "--models".into(),
        models_path.display().to_string(),
        "--server-url".into(),
        "http://127.0.0.1:1".into(),
        "--database-url".into(),
        "postgres://sap:sap@127.0.0.1:1/sap".into(),
        "--output".into(),
        run_path.display().to_string(),
    ];
    let error = sap_asr_eval::cli::execute(&args).await.unwrap_err();
    assert!(
        error.contains("no items remain allowed for evaluation"),
        "{error}"
    );
    assert!(error.contains("tuning_only"), "{error}");

    let mut strict_args = args;
    strict_args.push("--strict".into());
    let error = sap_asr_eval::cli::execute(&strict_args).await.unwrap_err();
    assert!(error.contains("strict"), "{error}");
    assert!(error.contains("tuning_only"), "{error}");
}

#[tokio::test]
async fn e2e_mixed_corpus_skips_disallowed_items_and_records_uses() {
    let state = FakeState::new();
    let server = spawn_server(Arc::clone(&state)).await;
    let database = spawn_postgres_probe().await;
    let directory = tempfile::tempdir().unwrap();
    let mut corpus = make_corpus(directory.path());
    corpus.schema = 2;
    corpus.sources = BTreeMap::from([
        (
            "open".into(),
            Source {
                allowed_uses: vec![AllowedUse::Evaluation, AllowedUse::Tuning],
            },
        ),
        (
            "tuning_only".into(),
            Source {
                allowed_uses: vec![AllowedUse::Tuning],
            },
        ),
    ]);
    corpus.items[0].source_id = Some("open".into());
    let audio = wav_bytes();
    std::fs::write(directory.path().join("audio/two.wav"), &audio).unwrap();
    let mut second = corpus.items[0].clone();
    second.id = "two".into();
    second.session = "s2".into();
    second.source_id = Some("tuning_only".into());
    second.audio.path = "audio/two.wav".into();
    second.audio.sha256 = sha256_hex(&audio);
    second.audio.variants.clear();
    corpus.items.push(second);

    let outcome = run_e2e(
        &corpus,
        directory.path(),
        &runner(&server),
        &upload_only_config(&server, &database),
        None,
        |_| Ok(()),
    )
    .await
    .unwrap();
    assert_eq!(outcome.report.recordings.len(), 1);
    assert_eq!(outcome.report.recordings[0].item_id, "one");
    let expected_excluded = ExcludedItems {
        purpose: AllowedUse::Evaluation,
        items: 1,
        sources: BTreeMap::from([("tuning_only".into(), 1)]),
    };
    assert_eq!(
        outcome.report.excluded_by_allowed_uses,
        vec![expected_excluded.clone()]
    );
    assert!(outcome.report.render_text().contains("Filtered data:"));
    assert!(outcome.report.render_text().contains("tuning_only=1"));
    assert_eq!(
        outcome.run.systems["consensus"].keys().collect::<Vec<_>>(),
        vec!["one"]
    );
    assert_eq!(outcome.run.allowed_uses.len(), 1);
    assert_eq!(
        outcome.run.allowed_uses["one"].source_id.as_deref(),
        Some("open")
    );
    assert_eq!(
        outcome.run.allowed_uses["one"].allowed_uses,
        vec![AllowedUse::Evaluation, AllowedUse::Tuning]
    );
    assert_eq!(
        outcome.run.excluded_by_allowed_uses,
        vec![expected_excluded]
    );
}

fn upload_only_config(server: &str, database: &str) -> E2eConfig {
    E2eConfig {
        live_sessions: false,
        webm_opus: false,
        speaker_matching: false,
        ..config(server, database)
    }
}

#[tokio::test]
async fn e2e_resume_skips_completed_upload_items() {
    let state = FakeState::new();
    let server = spawn_server(Arc::clone(&state)).await;
    let database = spawn_postgres_probe().await;
    let directory = tempfile::tempdir().unwrap();
    let corpus = make_corpus(directory.path());
    let outcome = run_e2e(
        &corpus,
        directory.path(),
        &runner(&server),
        &upload_only_config(&server, &database),
        None,
        |_| Ok(()),
    )
    .await
    .unwrap();
    let first_chunks = *state.upload_chunks.lock().unwrap();
    assert!(first_chunks > 0);
    let resumed = run_e2e(
        &corpus,
        directory.path(),
        &runner(&server),
        &upload_only_config(&server, &database),
        Some(outcome.run),
        |_| Ok(()),
    )
    .await
    .unwrap();
    assert!(resumed.report.recordings.is_empty());
    assert_eq!(*state.upload_chunks.lock().unwrap(), first_chunks);
}

#[tokio::test]
async fn e2e_resume_reruns_items_that_failed_quality_checks() {
    let state = FakeState::new();
    *state.mode.lock().unwrap() = Mode::WrongWords;
    let server = spawn_server(Arc::clone(&state)).await;
    let database = spawn_postgres_probe().await;
    let directory = tempfile::tempdir().unwrap();
    let corpus = make_corpus(directory.path());
    let config = upload_only_config(&server, &database);
    let failed = run_e2e(
        &corpus,
        directory.path(),
        &runner(&server),
        &config,
        None,
        |_| Ok(()),
    )
    .await
    .unwrap();
    let first_chunks = *state.upload_chunks.lock().unwrap();
    assert!(
        failed
            .report
            .failures()
            .iter()
            .any(|(_, failure)| failure.stage == sap_asr_eval::e2e::E2eStage::Words)
    );
    let saved = &failed.run.systems["consensus"]["one"];
    assert!(saved.error.is_none());
    assert!(saved.is_usable());
    assert!(failed.run.e2e_failed_items.contains("one"));

    let resumed = run_e2e(
        &corpus,
        directory.path(),
        &runner(&server),
        &config,
        Some(failed.run),
        |_| Ok(()),
    )
    .await
    .unwrap();
    assert!(*state.upload_chunks.lock().unwrap() > first_chunks);
    assert!(
        resumed
            .report
            .failures()
            .iter()
            .any(|(_, failure)| failure.stage == sap_asr_eval::e2e::E2eStage::Words)
    );
    assert!(resumed.run.e2e_failed_items.contains("one"));

    *state.mode.lock().unwrap() = Mode::Good;
    let passed = run_e2e(
        &corpus,
        directory.path(),
        &runner(&server),
        &config,
        Some(resumed.run),
        |_| Ok(()),
    )
    .await
    .unwrap();
    assert_eq!(passed.report.failures(), Vec::new());
    assert!(!passed.run.e2e_failed_items.contains("one"));
}

#[tokio::test]
async fn e2e_runs_keyterm_conditions_and_resumes_them() {
    let state = FakeState::new();
    let server = spawn_server(Arc::clone(&state)).await;
    let database = spawn_postgres_probe().await;
    let directory = tempfile::tempdir().unwrap();
    let mut corpus = make_corpus(directory.path());
    corpus.items[0].keyterms = Some(sap_asr_eval::manifest::KeytermMetadata {
        kind: sap_asr_eval::manifest::KeytermKind::Term,
        terms: vec![sap_asr_eval::manifest::KeytermTerm {
            term: "hello".into(),
            alternates: vec![],
        }],
    });
    let outcome = run_e2e(
        &corpus,
        directory.path(),
        &runner(&server),
        &upload_only_config(&server, &database),
        None,
        |_| Ok(()),
    )
    .await
    .unwrap();
    assert_eq!(outcome.report.failures(), Vec::new());
    assert_eq!(outcome.report.recordings.len(), 3);
    let transports: Vec<&str> = outcome
        .report
        .recordings
        .iter()
        .map(|recording| recording.transport.as_str())
        .collect();
    assert!(transports.contains(&"upload"), "{transports:?}");
    assert!(transports.contains(&"upload_keyterm_own"), "{transports:?}");
    assert!(
        transports.contains(&"upload_keyterm_long"),
        "{transports:?}"
    );
    let conditions = &outcome.run.keyterm_results["consensus"]["one"];
    assert!(conditions.contains_key(&sap_asr_eval::keyterms::KeytermCondition::Own));
    assert!(conditions.contains_key(&sap_asr_eval::keyterms::KeytermCondition::Long));
    let report = sap_asr_eval::report::report(&corpus, &outcome.run, None, 0.0).unwrap();
    assert!(!report.keyterms.is_empty());
    assert!(report.render_text().contains("Key terms:"));
    assert_eq!(state.recordings.lock().unwrap().len(), 0);
    assert_eq!(state.deleted_recordings.lock().unwrap().len(), 3);

    let chunks = *state.upload_chunks.lock().unwrap();
    let resumed = run_e2e(
        &corpus,
        directory.path(),
        &runner(&server),
        &upload_only_config(&server, &database),
        Some(outcome.run),
        |_| Ok(()),
    )
    .await
    .unwrap();
    assert!(resumed.report.recordings.is_empty());
    assert_eq!(*state.upload_chunks.lock().unwrap(), chunks);
}

#[tokio::test]
async fn e2e_keyterm_resume_keeps_none_failure_when_own_and_long_pass() {
    let state = FakeState::new();
    let server = spawn_server(Arc::clone(&state)).await;
    let database = spawn_postgres_probe().await;
    let directory = tempfile::tempdir().unwrap();
    let mut corpus = make_corpus(directory.path());
    corpus.items[0].keyterms = Some(sap_asr_eval::manifest::KeytermMetadata {
        kind: sap_asr_eval::manifest::KeytermKind::Term,
        terms: vec![sap_asr_eval::manifest::KeytermTerm {
            term: "hello".into(),
            alternates: vec![],
        }],
    });
    state.fail_without_keyterms.store(true, Ordering::Relaxed);
    let failed = run_e2e(
        &corpus,
        directory.path(),
        &runner(&server),
        &upload_only_config(&server, &database),
        None,
        |_| Ok(()),
    )
    .await
    .unwrap();
    assert!(
        failed
            .report
            .failures()
            .iter()
            .any(|(recording, failure)| recording == "one [upload]"
                && failure.stage == sap_asr_eval::e2e::E2eStage::Words)
    );
    assert!(failed.run.e2e_failed_items.contains("one"));
    assert!(
        failed
            .run
            .e2e_failed_conditions
            .get("one")
            .unwrap()
            .contains(&sap_asr_eval::keyterms::KeytermCondition::None)
    );
    assert!(
        !failed
            .run
            .e2e_failed_conditions
            .get("one")
            .unwrap()
            .contains(&sap_asr_eval::keyterms::KeytermCondition::Own)
    );
    assert!(
        failed.run.keyterm_results["consensus"]["one"]
            .contains_key(&sap_asr_eval::keyterms::KeytermCondition::Own)
    );
    assert!(
        failed.run.keyterm_results["consensus"]["one"]
            .contains_key(&sap_asr_eval::keyterms::KeytermCondition::Long)
    );

    let chunks = *state.upload_chunks.lock().unwrap();
    state.fail_without_keyterms.store(false, Ordering::Relaxed);
    let resumed = run_e2e(
        &corpus,
        directory.path(),
        &runner(&server),
        &upload_only_config(&server, &database),
        Some(failed.run),
        |_| Ok(()),
    )
    .await
    .unwrap();
    assert_eq!(resumed.report.failures(), Vec::new());
    assert_eq!(resumed.report.recordings.len(), 1);
    assert_eq!(resumed.report.recordings[0].recording, "one [upload]");
    assert!(*state.upload_chunks.lock().unwrap() > chunks);
    assert!(!resumed.run.e2e_failed_items.contains("one"));
    assert!(!resumed.run.e2e_failed_conditions.contains_key("one"));
    assert!(
        resumed.run.keyterm_results["consensus"]["one"]
            .contains_key(&sap_asr_eval::keyterms::KeytermCondition::Own)
    );
}
