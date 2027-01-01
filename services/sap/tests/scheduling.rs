use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{
    AudioObject, AudioObjectId, DraftMode, RecordingSource, ResourceOwner, SessionId, Transcript,
    TranscriptStatus, Utterance,
};
use sap_processing::{
    AudioInput, StreamEvent, StreamingSession, TranscribeError, TranscribePolicy, Transcriber,
    pcm16k_to_wav,
};
use sap_server::api;
use sap_server::correction::CorrectionHandler;
use sap_server::scheduling::{Roles, SchedulingState};
use sap_server::shutdown::Shutdown;
use sap_store::Store;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

static TEST_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();

struct FakeStreaming;

#[async_trait]
impl Transcriber for FakeStreaming {
    async fn transcribe(
        &self,
        _audio: AudioInput<'_>,
        _policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        Err(TranscribeError("streaming-only fake".into()))
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    async fn open_stream(
        &self,
        _language: Option<&str>,
    ) -> Result<Box<dyn StreamingSession>, TranscribeError> {
        Ok(Box::new(FakeStreamSession))
    }
}

struct FakeStreamSession;

#[async_trait]
impl StreamingSession for FakeStreamSession {
    async fn push_pcm(&mut self, pcm: &[i16]) -> Result<Vec<StreamEvent>, TranscribeError> {
        Ok(vec![StreamEvent::Partial {
            text: format!("live {} samples", pcm.len()),
        }])
    }

    async fn finish(&mut self) -> Result<Vec<StreamEvent>, TranscribeError> {
        Ok(Vec::new())
    }
}

struct StaticTranscriber {
    text: &'static str,
    calls: Arc<AtomicUsize>,
    release: Option<Arc<tokio::sync::Semaphore>>,
    started: Option<Arc<tokio::sync::Notify>>,
}

impl StaticTranscriber {
    fn new(text: &'static str) -> Self {
        Self {
            text,
            calls: Arc::new(AtomicUsize::new(0)),
            release: None,
            started: None,
        }
    }
}

#[async_trait]
impl Transcriber for StaticTranscriber {
    async fn transcribe(
        &self,
        _audio: AudioInput<'_>,
        _policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(started) = &self.started {
            started.notify_one();
        }
        if let Some(release) = &self.release {
            release.acquire().await.unwrap().forget();
        }
        Ok(Transcript {
            language_evidence: None,
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            languages: Vec::new(),
            utterances: vec![Utterance {
                id: Uuid::new_v4(),
                start_ms: 0,
                end_ms: 500,
                text: self.text.into(),
                speaker: None,
                words: Vec::new(),
                agreement_score: None,
                confidence_score: None,
                flagged_for_review: false,
                flag_reasons: Vec::new(),
                contested_spans: Vec::new(),
                keyterms: Vec::new(),
                echo: None,
                language: None,
                language_confidence: None,
                language_source: None,
            }],
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            invented_text_removed: Default::default(),
        })
    }
}

struct Fixture {
    _lock: tokio::sync::MutexGuard<'static, ()>,
    _db_lock: sqlx::pool::PoolConnection<sqlx::Postgres>,
    store: Store,
    local: Arc<LocalAudioStore>,
    audio_stores: AudioStoreRegistry,
    root: std::path::PathBuf,
}

async fn fixture() -> Fixture {
    let lock = TEST_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await;
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424242)")
        .execute(&mut *db_lock)
        .await
        .unwrap();
    sqlx::query(
        "TRUNCATE audio_objects, jobs, work_items, sessions, correction_windows, recordings CASCADE",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let auth = sap_server::auth::AuthService::for_local_tests(store.clone())
        .await
        .unwrap();
    drop(auth);
    let root = std::env::temp_dir().join(format!("sap-scheduling-{}", Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local.clone() as Arc<dyn AudioStore>)]);
    let audio_stores = AudioStoreRegistry::new("local", stores).unwrap();
    Fixture {
        _lock: lock,
        _db_lock: db_lock,
        store,
        local,
        audio_stores,
        root,
    }
}

fn owner() -> ResourceOwner {
    sap_server::auth::LOCAL_OWNER
}

fn wav_bytes(samples: usize) -> Vec<u8> {
    pcm16k_to_wav(&vec![0_i16; samples.max(1)]).unwrap()
}

fn app_state(fixture: &Fixture, scheduling: Arc<SchedulingState>, live: bool) -> api::AppState {
    api::AppState {
        shutdown: Default::default(),
        store: fixture.store.clone(),
        auth: sap_server::auth::AuthService::new(
            fixture.store.clone(),
            sap_server::auth::AuthMode::Disabled,
        ),
        audio_stores: fixture.audio_stores.clone(),
        speaker_sources: Default::default(),
        embedder: None,
        live_transcriber: live.then(|| Arc::new(FakeStreaming) as Arc<dyn Transcriber>),
        pipeline: None,
        cluster: None,
        tts: None,
        agent: None,
        acoustic_wake: None,
        models: None,
        compliance: Default::default(),
        speech_second_check: Default::default(),
        filter_invented_text: true,
        audit: Default::default(),
        settings: Default::default(),
        scheduling,
        email: None,
    }
}

async fn start_server(state: api::AppState) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, api::router(state)).await.unwrap();
    });
    (format!("ws://{address}"), server)
}

async fn connect_session(
    base: &str,
    session: SessionId,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    let (mut socket, _) =
        tokio_tungstenite::connect_async(format!("{base}/v1/sessions/{session}/stream"))
            .await
            .unwrap();
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Message::Text(text) = message {
            let value: Value = serde_json::from_str(&text).unwrap();
            if value["type"] == "snapshot" {
                return socket;
            }
        }
    }
}

async fn next_transcript(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> Value {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .expect("message timeout")
            .expect("socket ended")
            .expect("socket error");
        if let Message::Text(text) = message {
            let value: Value = serde_json::from_str(&text).unwrap();
            if value["type"] == "transcript" {
                return value;
            }
        }
    }
}

async fn create_live_session_with_recording(store: &Store, policy: Value) -> SessionId {
    let session = store
        .create_session(owner(), "local", DraftMode::Server, "audio/wav", policy)
        .await
        .unwrap();
    store
        .create_recording(owner(), session, RecordingSource::Live, None, None, None)
        .await
        .unwrap();
    session
}

async fn put_audio(fixture: &Fixture, key: &str, wav: &[u8]) -> AudioObject {
    let mut reader = wav;
    fixture.local.put(key, &mut reader).await.unwrap();
    let audio = AudioObject {
        id: AudioObjectId::new(),
        destination: "local".into(),
        object_key: key.into(),
        media_type: "audio/wav".into(),
        size_bytes: i64::try_from(wav.len()).unwrap(),
    };
    fixture.store.create_audio(owner(), &audio).await.unwrap();
    audio
}

async fn wait_job_status(store: &Store, job_id: sap_domain::JobId, status: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let current: String = sqlx::query_scalar("SELECT status FROM jobs WHERE id = $1")
            .bind(job_id.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
        if current == status {
            return;
        }
        assert_ne!(current, "failed", "job {job_id} failed");
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for job {job_id} (status {current}, wanted {status})"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn live_transcript_completes_while_recording_worker_is_blocked() {
    let fixture = fixture().await;
    let scheduling = Arc::new(SchedulingState::new(Roles::all(), 4, 64, 30_000));
    let (base, server) = start_server(app_state(&fixture, scheduling.clone(), true)).await;

    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let started = Arc::new(tokio::sync::Notify::new());
    let started_wait = started.notified();
    let recording_transcriber = StaticTranscriber {
        text: "recording done",
        calls: Arc::new(AtomicUsize::new(0)),
        release: Some(release.clone()),
        started: Some(started.clone()),
    };
    let wav = wav_bytes(16_000);
    let audio = put_audio(&fixture, "recording-blocked.wav", &wav).await;
    let job = fixture
        .store
        .create_job_in(owner(), audio.id, json!({}), "recordings", 0)
        .await
        .unwrap();
    let worker_shutdown = Shutdown::new();
    let worker_store = fixture.store.clone();
    let worker_stores = fixture.audio_stores.clone();
    let worker_scheduling = scheduling.clone();
    let worker_shutdown_clone = worker_shutdown.clone();
    let worker = tokio::spawn(async move {
        sap_server::worker::run_with_scheduling(
            worker_store,
            worker_stores,
            Arc::new(recording_transcriber),
            None,
            Default::default(),
            vec!["recordings".into(), "live-final".into()],
            "recordings-test".into(),
            None,
            None,
            sap_processing::ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            None,
            Vec::new(),
            worker_scheduling,
            worker_shutdown_clone,
            true,
        )
        .await;
    });
    tokio::time::timeout(Duration::from_secs(5), started_wait)
        .await
        .expect("recording worker started");

    let session = create_live_session_with_recording(&fixture.store, json!({})).await;
    let mut socket = connect_session(&base, session).await;
    let live_wav = wav_bytes(16_000);
    let frame = sap_server::upload::encode_chunk(0, 0, 0, &live_wav);
    let started_at = std::time::Instant::now();
    socket.send(Message::binary(frame)).await.unwrap();
    let transcript = next_transcript(&mut socket).await;
    assert!(
        transcript["transcript"]["utterances"][0]["text"]
            .as_str()
            .is_some_and(|text| text.starts_with("live ")),
        "{transcript}"
    );
    assert!(
        started_at.elapsed() < Duration::from_secs(2),
        "live text waited too long"
    );

    release.add_permits(1);
    wait_job_status(&fixture.store, job, "succeeded").await;
    let metrics = scheduling.prometheus_text();
    assert!(
        metrics.contains("sap_work_run_seconds_count{class=\"live\"} 1"),
        "{metrics}"
    );
    assert!(
        metrics.contains("sap_work_run_seconds_count{class=\"recording\"} 1"),
        "{metrics}"
    );
    worker_shutdown.begin(Duration::from_secs(1));
    tokio::time::timeout(Duration::from_secs(5), worker)
        .await
        .unwrap()
        .unwrap();
    server.abort();
    let _ = tokio::fs::remove_dir_all(&fixture.root).await;
}

#[tokio::test]
async fn live_capacity_refuses_new_sessions_clearly_and_releases() {
    let fixture = fixture().await;
    let scheduling = Arc::new(SchedulingState::new(Roles::all(), 1, 64, 30_000));
    let permit = scheduling.try_acquire_live().unwrap();
    let state = app_state(&fixture, scheduling.clone(), true);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, api::router(state)).await.unwrap();
    });
    let response = reqwest::Client::new()
        .post(format!("http://{address}/v1/sessions"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    let body = response.text().await.unwrap();
    assert!(body.contains("live capacity is full"), "{body}");
    drop(permit);
    let response = reqwest::Client::new()
        .post(format!("http://{address}/v1/sessions"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(scheduling.live_active_sessions(), 0);
    let metrics = scheduling.prometheus_text();
    assert!(
        metrics.contains("sap_work_skipped_reason_total{class=\"live\",reason=\"capacity\"} 1"),
        "{metrics}"
    );
    server.abort();
    let _ = tokio::fs::remove_dir_all(&fixture.root).await;
}

async fn wait_live_sessions(scheduling: &SchedulingState, expected: usize) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if scheduling.live_active_sessions() == expected {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {expected} active live sessions, got {}",
            scheduling.live_active_sessions()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn live_websocket_attach_refuses_at_capacity_and_releases_permit() {
    let fixture = fixture().await;
    let scheduling = Arc::new(SchedulingState::new(Roles::all(), 1, 64, 30_000));
    let (base, server) = start_server(app_state(&fixture, scheduling.clone(), true)).await;
    let first = create_live_session_with_recording(&fixture.store, json!({})).await;
    let second = create_live_session_with_recording(&fixture.store, json!({})).await;
    let socket = connect_session(&base, first).await;
    wait_live_sessions(&scheduling, 1).await;
    let error = tokio_tungstenite::connect_async(format!("{base}/v1/sessions/{second}/stream"))
        .await
        .expect_err("second live attach must be refused");
    match error {
        tokio_tungstenite::tungstenite::Error::Http(response) => {
            assert_eq!(response.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
            let body = response.body().clone().unwrap_or_default();
            let text = String::from_utf8_lossy(&body);
            assert!(text.contains("live capacity is full"), "{text}");
        }
        other => panic!("unexpected WebSocket attach error: {other}"),
    }
    drop(socket);
    wait_live_sessions(&scheduling, 0).await;
    let socket = connect_session(&base, second).await;
    wait_live_sessions(&scheduling, 1).await;
    drop(socket);
    wait_live_sessions(&scheduling, 0).await;
    server.abort();
    let _ = tokio::fs::remove_dir_all(&fixture.root).await;
}

#[tokio::test]
async fn client_draft_connection_does_not_consume_live_permit_until_requested() {
    let fixture = fixture().await;
    let scheduling = Arc::new(SchedulingState::new(Roles::all(), 1, 64, 30_000));
    let (base, server) = start_server(app_state(&fixture, scheduling.clone(), true)).await;
    let session = fixture
        .store
        .create_session(owner(), "local", DraftMode::Client, "audio/wav", json!({}))
        .await
        .unwrap();
    fixture
        .store
        .create_recording(owner(), session, RecordingSource::Live, None, None, None)
        .await
        .unwrap();
    let mut socket = connect_session(&base, session).await;
    assert_eq!(scheduling.live_active_sessions(), 0);
    socket
        .send(Message::text(
            json!({"type": "server_transcription"}).to_string(),
        ))
        .await
        .unwrap();
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Message::Text(text) = message {
            let value: Value = serde_json::from_str(&text).unwrap();
            if value["type"] == "transcription_source" {
                assert_eq!(value["source"], "server");
                break;
            }
        }
    }
    wait_live_sessions(&scheduling, 1).await;
    drop(socket);
    wait_live_sessions(&scheduling, 0).await;
    server.abort();
    let _ = tokio::fs::remove_dir_all(&fixture.root).await;
}

#[tokio::test]
async fn recordings_complete_while_live_sessions_stream() {
    let fixture = fixture().await;
    let scheduling = Arc::new(SchedulingState::new(Roles::all(), 8, 64, 30_000));
    let (base, server) = start_server(app_state(&fixture, scheduling.clone(), true)).await;
    let live_wav = wav_bytes(16_000);
    let mut live_tasks = Vec::new();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    for _ in 0..2 {
        let base = base.clone();
        let store = fixture.store.clone();
        let live_wav = live_wav.clone();
        let stop = stop.clone();
        live_tasks.push(tokio::spawn(async move {
            let session = create_live_session_with_recording(&store, json!({})).await;
            let mut socket = connect_session(&base, session).await;
            let mut sequence = 0_u64;
            while !stop.load(Ordering::Relaxed) {
                let frame = sap_server::upload::encode_chunk(0, 0, sequence, &live_wav);
                sequence += 1;
                if socket.send(Message::binary(frame)).await.is_err() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }));
    }
    tokio::time::sleep(Duration::from_millis(50)).await;

    let audio = put_audio(&fixture, "recording-during-live.wav", &live_wav).await;
    let job = fixture
        .store
        .create_job_in(owner(), audio.id, json!({}), "recordings", 0)
        .await
        .unwrap();
    let worker_shutdown = Shutdown::new();
    let worker_store = fixture.store.clone();
    let worker_stores = fixture.audio_stores.clone();
    let worker_scheduling = scheduling.clone();
    let worker_shutdown_clone = worker_shutdown.clone();
    let worker = tokio::spawn(async move {
        sap_server::worker::run_with_scheduling(
            worker_store,
            worker_stores,
            Arc::new(StaticTranscriber::new("recording finished")),
            None,
            Default::default(),
            vec!["recordings".into()],
            "recordings-live-test".into(),
            None,
            None,
            sap_processing::ComplianceRequirements::for_level(
                sap_processing::ComplianceLevel::Open,
            ),
            None,
            Vec::new(),
            worker_scheduling,
            worker_shutdown_clone,
            true,
        )
        .await;
    });
    tokio::time::timeout(
        Duration::from_secs(5),
        wait_job_status(&fixture.store, job, "succeeded"),
    )
    .await
    .expect("recording completed while live streamed");
    stop.store(true, Ordering::Relaxed);
    for task in live_tasks {
        task.abort();
    }
    worker_shutdown.begin(Duration::from_secs(1));
    let _ = tokio::time::timeout(Duration::from_secs(5), worker).await;
    server.abort();
    let _ = tokio::fs::remove_dir_all(&fixture.root).await;
}

#[tokio::test]
async fn live_and_uploaded_recordings_share_the_same_final_pass() {
    let fixture = fixture().await;
    let scheduling = Arc::new(SchedulingState::new(Roles::all(), 4, 64, 30_000));
    let wav = wav_bytes(16_000);
    let mut sessions = Vec::new();
    for source in [RecordingSource::Live, RecordingSource::Upload] {
        let session = fixture
            .store
            .create_session(owner(), "local", DraftMode::Server, "audio/wav", json!({}))
            .await
            .unwrap();
        fixture
            .store
            .create_recording(owner(), session, source, None, Some(wav.len() as i64), None)
            .await
            .unwrap();
        let key = format!("sessions/{session}/chunks/0/0/00000000000000000000");
        let mut reader = wav.as_slice();
        fixture.local.put(&key, &mut reader).await.unwrap();
        fixture
            .store
            .add_session_chunk(
                owner(),
                session,
                0,
                0,
                0,
                &key,
                i64::try_from(wav.len()).unwrap(),
            )
            .await
            .unwrap();
        sessions.push((source, session));
    }
    let live_jobs = fixture
        .store
        .close_session(owner(), sessions[0].1)
        .await
        .unwrap();
    let upload_jobs = fixture
        .store
        .close_session(owner(), sessions[1].1)
        .await
        .unwrap();
    let queues = vec!["recordings".into(), "live-final".into()];
    let transcribe_queues = queues.clone();
    let transcriber = Arc::new(StaticTranscriber::new("shared final pass"));
    let calls = transcriber.calls.clone();
    let shutdown = Shutdown::new();
    let transcribe_shutdown = shutdown.clone();
    let assembly_shutdown = shutdown.clone();
    let transcribe = tokio::spawn({
        let store = fixture.store.clone();
        let audio_stores = fixture.audio_stores.clone();
        let scheduling = scheduling.clone();
        async move {
            sap_server::worker::run_with_scheduling(
                store,
                audio_stores,
                transcriber,
                None,
                Default::default(),
                transcribe_queues,
                "transcribe-shared".into(),
                None,
                None,
                sap_processing::ComplianceRequirements::for_level(
                    sap_processing::ComplianceLevel::Open,
                ),
                None,
                Vec::new(),
                scheduling,
                transcribe_shutdown,
                true,
            )
            .await;
        }
    });
    let assembly = tokio::spawn({
        let store = fixture.store.clone();
        let audio_stores = fixture.audio_stores.clone();
        let scheduling = scheduling.clone();
        async move {
            sap_server::worker::run_session_assembly_with_scheduling(
                store,
                audio_stores,
                queues,
                "assembly-shared".into(),
                scheduling,
                assembly_shutdown,
            )
            .await;
        }
    });
    for job in live_jobs.iter().chain(upload_jobs.iter()) {
        tokio::time::timeout(
            Duration::from_secs(5),
            wait_job_status(&fixture.store, *job, "succeeded"),
        )
        .await
        .unwrap();
    }
    let live_transcript = fixture
        .store
        .get_session_transcript(owner(), sessions[0].1)
        .await
        .unwrap()
        .unwrap();
    let upload_transcript = fixture
        .store
        .get_session_transcript(owner(), sessions[1].1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(live_transcript.status, upload_transcript.status);
    assert_eq!(
        live_transcript
            .utterances
            .iter()
            .map(|utterance| utterance.text.as_str())
            .collect::<Vec<_>>(),
        upload_transcript
            .utterances
            .iter()
            .map(|utterance| utterance.text.as_str())
            .collect::<Vec<_>>()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let live_queue: (String, i16) =
        sqlx::query_as("SELECT queue, priority FROM jobs WHERE id = $1")
            .bind(live_jobs[0].0)
            .fetch_one(fixture.store.pool())
            .await
            .unwrap();
    let upload_queue: (String, i16) =
        sqlx::query_as("SELECT queue, priority FROM jobs WHERE id = $1")
            .bind(upload_jobs[0].0)
            .fetch_one(fixture.store.pool())
            .await
            .unwrap();
    assert_eq!((live_queue.0.as_str(), live_queue.1), ("live-final", 2));
    assert_eq!((upload_queue.0.as_str(), upload_queue.1), ("recordings", 0));
    let mut metrics = scheduling.prometheus_text();
    for _ in 0..100 {
        if metrics.contains("sap_work_run_seconds_count{class=\"recording\"} 2")
            && metrics.contains("sap_work_run_seconds_count{class=\"live_final\"} 2")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        metrics = scheduling.prometheus_text();
    }
    assert!(
        metrics.contains("sap_work_run_seconds_count{class=\"recording\"} 2"),
        "{metrics}"
    );
    assert!(
        metrics.contains("sap_work_run_seconds_count{class=\"live_final\"} 2"),
        "{metrics}"
    );
    shutdown.begin(Duration::from_secs(1));
    let _ = tokio::time::timeout(Duration::from_secs(5), transcribe).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), assembly).await;
    let _ = tokio::fs::remove_dir_all(&fixture.root).await;
}

fn correction_turn(index: u64) -> Utterance {
    Utterance {
        id: Uuid::new_v4(),
        start_ms: index * 1_000,
        end_ms: index * 1_000 + 900,
        text: "helo".into(),
        speaker: None,
        words: Vec::new(),
        agreement_score: None,
        confidence_score: None,
        flagged_for_review: false,
        flag_reasons: Vec::new(),
        contested_spans: Vec::new(),
        keyterms: Vec::new(),
        echo: None,
        language: None,
        language_confidence: None,
        language_source: None,
    }
}

#[tokio::test]
async fn recording_backlog_does_not_skip_ready_correction_and_late_windows_skip() {
    let fixture = fixture().await;
    let wav = wav_bytes(16_000);
    let audio = put_audio(&fixture, "backlog.wav", &wav).await;
    for _ in 0..8 {
        fixture
            .store
            .create_job_in(owner(), audio.id, json!({}), "recordings", 0)
            .await
            .unwrap();
    }
    let session = create_live_session_with_recording(
        &fixture.store,
        json!({
            "rolling_correction": {
                "enabled": true,
                "mode": "turn_count",
                "turn_count": 5
            }
        }),
    )
    .await;
    for index in 0..5_u64 {
        let samples = vec![0_i16; 900 * 16];
        let wav = pcm16k_to_wav(&samples).unwrap();
        let key = format!("sessions/{session}/chunks/0/0/{index:020}");
        let mut reader = wav.as_slice();
        fixture.local.put(&key, &mut reader).await.unwrap();
        fixture
            .store
            .add_session_chunk(
                owner(),
                session,
                0,
                0,
                index,
                &key,
                i64::try_from(wav.len()).unwrap(),
            )
            .await
            .unwrap();
    }
    let turns: Vec<_> = (0..5).map(correction_turn).collect();
    let outcome = fixture
        .store
        .record_live_turns_limited(owner(), session, &turns, Some(1))
        .await
        .unwrap();
    assert_eq!(outcome.windows.len(), 1);
    let transcriber = StaticTranscriber::new("hello world");
    let calls = transcriber.calls.clone();
    let handler = CorrectionHandler {
        store: fixture.store.clone(),
        audio_stores: fixture.audio_stores.clone(),
        transcriber: Arc::new(transcriber),
        filter_invented_text: true,
    };
    let scheduling = SchedulingState::new(Roles::all(), 4, 1, 30_000);
    assert!(
        handler
            .process_next_with("correction-test", Duration::from_secs(10), &scheduling)
            .await
            .unwrap()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let status: String = sqlx::query_scalar("SELECT status FROM correction_windows LIMIT 1")
        .fetch_one(fixture.store.pool())
        .await
        .unwrap();
    assert_ne!(status, "skipped");
    let pending: i64 = fixture
        .store
        .work_queue_depths()
        .await
        .unwrap()
        .get("recordings")
        .copied()
        .unwrap_or(0);
    assert_eq!(pending, 8);

    // Capacity-limited enqueue skips new windows with a reason.
    let limited_session = create_live_session_with_recording(
        &fixture.store,
        json!({
            "rolling_correction": {
                "enabled": true,
                "mode": "turn_count",
                "turn_count": 5
            }
        }),
    )
    .await;
    let limited_turns: Vec<_> = (5..10).map(correction_turn).collect();
    let skipped = fixture
        .store
        .record_live_turns_limited(owner(), limited_session, &limited_turns, Some(0))
        .await
        .unwrap();
    assert!(skipped.windows.is_empty());
    assert_eq!(skipped.skipped, 1);

    // Too-late windows are skipped before calling the model.
    let late_session = create_live_session_with_recording(
        &fixture.store,
        json!({
            "rolling_correction": {
                "enabled": true,
                "mode": "turn_count",
                "turn_count": 5
            }
        }),
    )
    .await;
    let late_turns: Vec<_> = (0..5).map(correction_turn).collect();
    let late = fixture
        .store
        .record_live_turns_limited(owner(), late_session, &late_turns, None)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE correction_windows SET created_at = now() - interval '60 seconds' WHERE id = $1",
    )
    .bind(late.windows[0])
    .execute(fixture.store.pool())
    .await
    .unwrap();
    let transcriber = StaticTranscriber::new("should not run");
    let calls = transcriber.calls.clone();
    let handler = CorrectionHandler {
        store: fixture.store.clone(),
        audio_stores: fixture.audio_stores.clone(),
        transcriber: Arc::new(transcriber),
        filter_invented_text: true,
    };
    let scheduling = SchedulingState::new(Roles::all(), 4, 64, 30_000);
    assert!(
        handler
            .process_next_with("correction-test", Duration::from_secs(10), &scheduling)
            .await
            .unwrap()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let status: String = sqlx::query_scalar("SELECT status FROM correction_windows WHERE id = $1")
        .bind(late.windows[0])
        .fetch_one(fixture.store.pool())
        .await
        .unwrap();
    assert_eq!(status, "skipped");
    let metrics = scheduling.prometheus_text();
    assert!(
        metrics
            .contains("sap_work_skipped_reason_total{class=\"correction\",reason=\"too_late\"} 1"),
        "{metrics}"
    );
    let _ = tokio::fs::remove_dir_all(&fixture.root).await;
}

#[tokio::test]
async fn metrics_endpoint_reports_work_classes_waiting_running_skipped_and_queue_depths() {
    let fixture = fixture().await;
    let scheduling = Arc::new(SchedulingState::new(Roles::all(), 4, 64, 30_000));
    scheduling
        .metrics
        .record_skip(sap_server::scheduling::WorkClass::Recording, "none");
    let wav = wav_bytes(16_000);
    let audio = put_audio(&fixture, "metrics.wav", &wav).await;
    fixture
        .store
        .create_job_in(owner(), audio.id, json!({}), "recordings", 0)
        .await
        .unwrap();
    let state = app_state(&fixture, scheduling.clone(), true);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, api::router(state)).await.unwrap();
    });
    let body = reqwest::Client::new()
        .get(format!("http://{address}/metrics"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        body.contains("sap_work_pending{queue=\"recordings\"} 1"),
        "{body}"
    );
    assert!(
        body.contains("sap_work_running{class=\"live\"} 0"),
        "{body}"
    );
    assert!(
        body.contains("sap_work_skipped_total{class=\"recording\"} 1"),
        "{body}"
    );
    assert!(body.contains("sap_live_active_sessions 0"), "{body}");
    assert!(body.contains("sap_correction_pending 0"), "{body}");
    assert!(
        body.contains("sap_work_waiting_seconds_count{class=\"correction\"} 0"),
        "{body}"
    );
    server.abort();
    let _ = tokio::fs::remove_dir_all(&fixture.root).await;
}
