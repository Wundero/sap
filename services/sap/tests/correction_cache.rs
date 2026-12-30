use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{DraftMode, Transcript};
use sap_processing::{
    AudioInput, StreamEvent, StreamingSession, TranscribeError, TranscribePolicy, Transcriber,
};
use sap_server::api;
use sap_store::Store;
use serde_json::{Value, json};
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
    store
        .ensure_local_owner(
            sap_server::auth::LOCAL_TENANT_ID,
            sap_server::auth::LOCAL_APP_ID,
            sap_server::auth::LOCAL_PRINCIPAL_ID,
        )
        .await
        .unwrap();
    (guard, store, db_lock)
}

struct LiveStream;

#[async_trait]
impl StreamingSession for LiveStream {
    async fn push_pcm(&mut self, _pcm: &[i16]) -> Result<Vec<StreamEvent>, TranscribeError> {
        Ok(vec![StreamEvent::Partial {
            text: "live".into(),
        }])
    }

    async fn finish(&mut self) -> Result<Vec<StreamEvent>, TranscribeError> {
        Ok(Vec::new())
    }
}

struct LiveStreaming;

#[async_trait]
impl Transcriber for LiveStreaming {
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
        Ok(Box::new(LiveStream))
    }
}

async fn state(store: &Store, local: Arc<LocalAudioStore>) -> api::AppState {
    let auth = sap_server::auth::AuthService::for_local_tests(store.clone())
        .await
        .unwrap();
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    api::AppState {
        cluster: None,
        shutdown: Default::default(),
        store: store.clone(),
        auth,
        audio_stores: AudioStoreRegistry::new("local", stores).unwrap(),
        speaker_sources: Default::default(),
        embedder: None,
        live_transcriber: Some(Arc::new(LiveStreaming)),
        pipeline: None,
        tts: None,
        agent: None,
        acoustic_wake: None,
        models: None,
        compliance: Default::default(),
        scheduling: Default::default(),
        audit: Default::default(),
    }
}

async fn start_server(state: api::AppState) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server =
        tokio::spawn(async move { axum::serve(listener, api::router(state)).await.unwrap() });
    (format!("ws://{address}"), server)
}

async fn connect(
    base: &str,
    session: sap_domain::SessionId,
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

async fn send_chunk(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    stream_id: u16,
    channel_index: u16,
    sequence: u64,
    payload: &[u8],
) {
    let frame = sap_server::upload::encode_chunk(stream_id, channel_index, sequence, payload);
    socket.send(Message::binary(frame)).await.unwrap();
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .expect("ack timeout")
            .expect("socket ended")
            .expect("socket error");
        if let Message::Text(text) = message {
            let value: Value = serde_json::from_str(&text).unwrap();
            if value["type"] == "chunk_ack" && value["sequence_index"].as_u64() == Some(sequence) {
                return;
            }
            if value["type"] == "error" {
                panic!("chunk {sequence} rejected: {value}");
            }
        }
    }
}

async fn wait_processed(store: &Store, session: sap_domain::SessionId, expected: u64) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let tracks = store
            .get_session_provisional_transcripts(sap_server::auth::LOCAL_OWNER, session)
            .await
            .unwrap();
        if tracks.first().and_then(|track| track.processed_samples) == Some(expected) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for processed samples {expected}, got {:?}",
            tracks.first().map(|track| track.processed_samples)
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn live_stream_caches_contiguous_webm_pcm_across_reconnect_and_restart() {
    let (_guard, store, _db_lock) = test_store().await;
    let root = std::env::temp_dir().join(format!(
        "sap-correction-cache-live-{}",
        uuid::Uuid::new_v4()
    ));
    let local = Arc::new(LocalAudioStore::new(&root));
    let compressed =
        include_bytes!("../../../crates/sap-processing/tests/fixtures/batch_tone.webm");
    let chunks: Vec<&[u8]> = compressed.chunks(4096).collect();
    let mut decoder = sap_processing::StreamingAudioDecoder::new().unwrap();
    let mut expected = Vec::new();
    for chunk in &chunks {
        decoder.push_into(chunk, &mut expected).await.unwrap();
    }
    decoder.end_input();
    while let Some(samples) = decoder.next_pcm().await.unwrap() {
        expected.extend(samples);
    }
    assert!(expected.len() > 30 * 16_000);
    let session = store
        .create_session(
            sap_server::auth::LOCAL_OWNER,
            "local",
            DraftMode::Server,
            "audio/webm",
            json!({"rolling_correction": {
                "enabled": true,
                "mode": "turn_count",
                "turn_count": 50
            }}),
        )
        .await
        .unwrap();
    store
        .create_recording(
            sap_server::auth::LOCAL_OWNER,
            session,
            sap_domain::RecordingSource::Live,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let (base, server) = start_server(state(&store, local.clone()).await).await;
    let mut socket = connect(&base, session).await;
    for (index, chunk) in chunks.iter().take(8).enumerate() {
        send_chunk(&mut socket, 0, 0, index as u64, chunk).await;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let tracks = store
            .get_session_provisional_transcripts(sap_server::auth::LOCAL_OWNER, session)
            .await
            .unwrap();
        if tracks
            .first()
            .and_then(|track| track.processed_samples)
            .unwrap_or(0)
            >= 8_000
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no early live audio processed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(socket);
    server.abort();
    // A fresh server process restores the track from chunks and must keep appending cache.
    let (base, server) = start_server(state(&store, local.clone()).await).await;
    let mut socket = connect(&base, session).await;
    for (offset, chunk) in chunks.iter().skip(8).enumerate() {
        let index = offset + 8;
        send_chunk(&mut socket, 0, 0, index as u64, chunk).await;
    }
    wait_processed(&store, session, u64::try_from(expected.len()).unwrap()).await;

    let segments = store
        .list_session_audio_cache(sap_server::auth::LOCAL_OWNER, session)
        .await
        .unwrap();
    assert!(
        !segments.is_empty(),
        "expected cached decoded audio segments"
    );
    let mut expected_start = 0_u64;
    let mut cached = Vec::new();
    for segment in &segments {
        assert_eq!(
            segment.start_sample, expected_start,
            "cache must be contiguous"
        );
        assert_eq!(segment.stream_id, 0);
        assert_eq!(segment.channel_index, 0);
        let mut reader = local.get(&segment.object_key).await.unwrap();
        let mut bytes = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut reader, &mut bytes)
            .await
            .unwrap();
        assert_eq!(bytes.len(), usize::try_from(segment.size_bytes).unwrap());
        assert_eq!(
            bytes.len(),
            usize::try_from(segment.end_sample - segment.start_sample).unwrap() * 2
        );
        cached.extend(
            bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| i16::from_le_bytes(*pair)),
        );
        expected_start = segment.end_sample;
    }
    assert_eq!(expected_start, u64::try_from(expected.len()).unwrap());
    assert_eq!(cached, expected);
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}
