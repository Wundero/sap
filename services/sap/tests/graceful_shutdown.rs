use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{AudioObject, AudioObjectId, DraftMode, JobId, JobStatus, WorkKind};
use sap_server::api;
use sap_server::auth::{self, AuthService};
use sap_server::shutdown::Shutdown;
use sap_store::{Claim, Store};
use sap_worker::{HandlerError, HandlerOutcome, WorkHandler, WorkerOptions};
use serde_json::json;
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::Message;

static TEST_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();

async fn test_store() -> (
    tokio::sync::MutexGuard<'static, ()>,
    Store,
    sqlx::pool::PoolConnection<sqlx::Postgres>,
) {
    let guard = TEST_LOCK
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
    sqlx::query("TRUNCATE audio_objects, jobs, work_items, sessions CASCADE")
        .execute(store.pool())
        .await
        .unwrap();
    AuthService::for_local_tests(store.clone()).await.unwrap();
    (guard, store, db_lock)
}

async fn queue_job(store: &Store, label: &str) -> JobId {
    let id = AudioObjectId::new();
    store
        .create_audio(
            auth::LOCAL_OWNER,
            &AudioObject {
                id,
                destination: "local".into(),
                object_key: format!("{label}-{id}"),
                media_type: "audio/wav".into(),
                size_bytes: 1,
            },
        )
        .await
        .unwrap();
    store
        .create_job(auth::LOCAL_OWNER, id, json!({}))
        .await
        .unwrap()
}

fn worker_options(worker_id: &str) -> WorkerOptions {
    WorkerOptions {
        worker_id: worker_id.into(),
        kinds: vec![WorkKind::Transcribe],
        lease: Duration::from_secs(10),
        queues: vec!["default".into()],
        retry_delay: Duration::ZERO,
    }
}

struct GateHandler {
    started: Arc<Notify>,
    release: Arc<Notify>,
}

#[async_trait]
impl WorkHandler for GateHandler {
    async fn handle(&self, _claim: &Claim) -> Result<HandlerOutcome, HandlerError> {
        self.started.notify_one();
        self.release.notified().await;
        Ok(HandlerOutcome::Complete(json!({"text": "done"})))
    }
}

struct HangingHandler {
    started: Arc<Notify>,
}

#[async_trait]
impl WorkHandler for HangingHandler {
    async fn handle(&self, _claim: &Claim) -> Result<HandlerOutcome, HandlerError> {
        self.started.notify_one();
        std::future::pending().await
    }
}

#[tokio::test]
async fn shutdown_during_live_session_notifies_reconnect_and_preserves_acked_audio() {
    let (_guard, store, _db_lock) = test_store().await;
    let root = std::env::temp_dir().join(format!("sap-shutdown-live-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local.clone() as Arc<dyn AudioStore>)]);
    let audio_stores = AudioStoreRegistry::new("local", stores).unwrap();
    let auth = AuthService::for_local_tests(store.clone()).await.unwrap();
    let session = store
        .create_session(
            auth::LOCAL_OWNER,
            "local",
            DraftMode::Client,
            "audio/wav",
            json!({}),
        )
        .await
        .unwrap();
    let shutdown = Shutdown::new();
    let app = api::router(api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        store: store.clone(),
        auth,
        audio_stores,
        speaker_sources: Default::default(),
        embedder: None,
        live_transcriber: None,
        pipeline: None,
        tts: None,
        agent: None,
        acoustic_wake: None,
        models: None,
        cluster: None,
        compliance: Default::default(),
        shutdown: shutdown.clone(),
        scheduling: Default::default(),
        audit: Default::default(),
        settings: Default::default(),
        email: None,
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let client = reqwest::Client::new();
    let ready = client
        .get(format!("http://{address}/ready"))
        .send()
        .await
        .unwrap();
    assert_eq!(ready.status().as_u16(), 200);
    assert_eq!(ready.text().await.unwrap(), "ready");

    let (mut socket, _) =
        tokio_tungstenite::connect_async(format!("ws://{address}/v1/sessions/{session}/stream"))
            .await
            .unwrap();
    assert_eq!(next_json(&mut socket).await["type"], "snapshot");
    let wav = wav_bytes();
    let frame = sap_server::upload::encode_chunk(0, 0, 0, &wav);
    socket.send(Message::binary(frame)).await.unwrap();
    let ack = next_json(&mut socket).await;
    assert_eq!(ack["type"], "chunk_ack");
    assert_eq!(ack["sequence_index"], 0);
    assert_eq!(ack["watermark"], 1);

    shutdown.begin(Duration::from_secs(5));
    let ready = client
        .get(format!("http://{address}/ready"))
        .send()
        .await
        .unwrap();
    assert_eq!(ready.status().as_u16(), 503);
    assert_eq!(ready.text().await.unwrap(), "draining");
    let health = client
        .get(format!("http://{address}/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(health.status().as_u16(), 200);

    let message = next_json(&mut socket).await;
    assert_eq!(message["type"], "error");
    assert_eq!(message["code"], "server_shutting_down");
    assert_eq!(message["reconnect"], true);

    let chunks = store
        .list_session_chunks(auth::LOCAL_OWNER, session)
        .await
        .unwrap();
    assert_eq!(chunks.len(), 1);
    let mut reader = local.get(&chunks[0].object_key).await.unwrap();
    let mut stored = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut reader, &mut stored)
        .await
        .unwrap();
    assert_eq!(stored, wav);
    assert_eq!(
        store
            .get_session(auth::LOCAL_OWNER, session)
            .await
            .unwrap()
            .unwrap()
            .status,
        sap_domain::SessionStatus::Open
    );
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn shutdown_stops_claiming_and_finishes_current_job_before_deadline() {
    let (_guard, store, _db_lock) = test_store().await;
    let first = queue_job(&store, "first").await;
    let second = queue_job(&store, "second").await;
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let handler = GateHandler {
        started: started.clone(),
        release: release.clone(),
    };
    let shutdown = Shutdown::new();
    let worker_store = store.clone();
    let worker_shutdown = shutdown.subscribe();
    let options = worker_options("worker-a");
    let worker = tokio::spawn(async move {
        sap_worker::run_loop(&worker_store, &handler, &options, worker_shutdown).await;
    });
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("job did not start");
    shutdown.begin(Duration::from_secs(10));
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), worker)
        .await
        .expect("worker did not stop")
        .unwrap();

    let first_snapshot = store
        .get_job(auth::LOCAL_OWNER, first)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first_snapshot.job.status, JobStatus::Succeeded);
    assert_eq!(first_snapshot.result.unwrap()["text"], "done");
    let second_snapshot = store
        .get_job(auth::LOCAL_OWNER, second)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second_snapshot.job.status, JobStatus::Queued);
    let second_status: String =
        sqlx::query_scalar("SELECT status FROM work_items WHERE job_id = $1")
            .bind(second.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(second_status, "pending");
}

#[tokio::test]
async fn shutdown_releases_current_job_at_deadline() {
    let (_guard, store, _db_lock) = test_store().await;
    let job = queue_job(&store, "hanging").await;
    let started = Arc::new(Notify::new());
    let handler = HangingHandler {
        started: started.clone(),
    };
    let shutdown = Shutdown::new();
    let worker_store = store.clone();
    let worker_shutdown = shutdown.subscribe();
    let options = worker_options("worker-a");
    let worker = tokio::spawn(async move {
        sap_worker::run_loop(&worker_store, &handler, &options, worker_shutdown).await;
    });
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("job did not start");
    shutdown.begin(Duration::from_millis(150));
    tokio::time::timeout(Duration::from_secs(5), worker)
        .await
        .expect("worker did not stop")
        .unwrap();

    let status: String = sqlx::query_scalar("SELECT status FROM work_items WHERE job_id = $1")
        .bind(job.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
    let lease_owner: Option<String> =
        sqlx::query_scalar("SELECT lease_owner FROM work_items WHERE job_id = $1")
            .bind(job.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
    let attempts: i32 = sqlx::query_scalar("SELECT attempts FROM work_items WHERE job_id = $1")
        .bind(job.0)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(status, "pending");
    assert!(lease_owner.is_none());
    assert_eq!(attempts, 0);

    let claimed = store
        .claim("worker-b", &[WorkKind::Transcribe], Duration::from_secs(10))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.job_id, job);
    assert!(store.release(&claimed).await.unwrap());
}

async fn next_json(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> serde_json::Value {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .expect("message timeout")
            .expect("socket ended")
            .expect("socket error");
        if let Message::Text(text) = message {
            return serde_json::from_str(&text).unwrap();
        }
    }
}

fn wav_bytes() -> Vec<u8> {
    let data_len: u32 = 16000;
    let mut bytes = Vec::with_capacity(44 + data_len as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&16000_u32.to_le_bytes());
    bytes.extend_from_slice(&32000_u32.to_le_bytes());
    bytes.extend_from_slice(&2_u16.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    bytes.resize(44 + data_len as usize, 0);
    bytes
}
