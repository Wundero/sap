use std::collections::HashMap;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use sap_audio_store::{
    AudioMetadata, AudioStore, AudioStoreError, AudioStoreRegistry, ByteStream, LocalAudioStore,
};
use sap_domain::{DraftMode, Transcript, TranscriptStatus, Utterance, Word};
use sap_processing::{
    AudioInput, StreamEvent, StreamingAudioDecoder, StreamingSession, TranscribeError,
    TranscribePolicy, Transcriber, pcm16k_to_wav,
};
use sap_server::api;
use sap_server::correction::CorrectionHandler;
use sap_store::Store;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, ReadBuf};
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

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
        Ok(vec![
            StreamEvent::Final {
                text: "live".into(),
                language: None,
            },
            StreamEvent::TurnEnd,
        ])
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

async fn state(store: &Store, local: Arc<dyn AudioStore>) -> api::AppState {
    let auth = sap_server::auth::AuthService::for_local_tests(store.clone())
        .await
        .unwrap();
    let stores: HashMap<String, Arc<dyn AudioStore>> = HashMap::from([("local".to_owned(), local)]);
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
        speech_second_check: Default::default(),
        filter_invented_text: true,
        scheduling: Default::default(),
        audit: Default::default(),
        settings: Default::default(),
        email: None,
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
        let processed = tracks
            .first()
            .and_then(|track| track.processed_samples)
            .unwrap_or(0);
        let cached_end = store
            .list_session_audio_cache(sap_server::auth::LOCAL_OWNER, session)
            .await
            .unwrap()
            .into_iter()
            .map(|segment| segment.end_sample)
            .max()
            .unwrap_or(0);
        if processed >= 8_000 && cached_end == processed {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no early live audio processed/cached"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(socket);
    tokio::time::sleep(Duration::from_millis(100)).await;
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
    assert!(
        segments.len() <= 6,
        "live cache should coalesce 40 s into ~10 s segments, got {}",
        segments.len()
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
    let cache_keys: Vec<String> = segments
        .iter()
        .map(|segment| segment.object_key.clone())
        .collect();
    let recording = store
        .get_recording_by_session(sap_server::auth::LOCAL_OWNER, session)
        .await
        .unwrap()
        .unwrap()
        .id;
    let http = format!("http://{}", base.trim_start_matches("ws://"));
    let response = reqwest::Client::new()
        .delete(format!("{http}/v1/recordings/{recording}"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::NO_CONTENT);
    assert!(
        store
            .list_session_audio_cache(sap_server::auth::LOCAL_OWNER, session)
            .await
            .unwrap()
            .is_empty()
    );
    for key in &cache_keys {
        assert!(
            matches!(local.head(key).await, Err(AudioStoreError::NotFound(_))),
            "cache object {key} must be deleted with the session"
        );
    }
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[derive(Clone)]
struct CountingStore {
    inner: Arc<LocalAudioStore>,
    bytes_read: Arc<AtomicU64>,
    get_calls: Arc<AtomicUsize>,
    keys_read: Arc<Mutex<Vec<String>>>,
}

impl CountingStore {
    fn new(inner: Arc<LocalAudioStore>) -> Self {
        Self {
            inner,
            bytes_read: Arc::new(AtomicU64::new(0)),
            get_calls: Arc::new(AtomicUsize::new(0)),
            keys_read: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn reset(&self) {
        self.bytes_read.store(0, Ordering::SeqCst);
        self.get_calls.store(0, Ordering::SeqCst);
        self.keys_read.lock().unwrap().clear();
    }

    fn bytes_read(&self) -> u64 {
        self.bytes_read.load(Ordering::SeqCst)
    }

    fn get_calls(&self) -> usize {
        self.get_calls.load(Ordering::SeqCst)
    }

    fn keys_read(&self) -> Vec<String> {
        self.keys_read.lock().unwrap().clone()
    }
}

struct CountingReader {
    inner: ByteStream,
    bytes_read: Arc<AtomicU64>,
}

impl AsyncRead for CountingReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &result {
            let read = buf.filled().len().saturating_sub(before);
            if read > 0 {
                self.bytes_read.fetch_add(read as u64, Ordering::SeqCst);
            }
        }
        result
    }
}

#[async_trait]
impl AudioStore for CountingStore {
    async fn put(
        &self,
        key: &str,
        reader: &mut (dyn AsyncRead + Unpin + Send),
    ) -> Result<AudioMetadata, AudioStoreError> {
        self.inner.put(key, reader).await
    }

    async fn get(&self, key: &str) -> Result<ByteStream, AudioStoreError> {
        self.get_calls.fetch_add(1, Ordering::SeqCst);
        self.keys_read.lock().unwrap().push(key.to_owned());
        let inner = self.inner.get(key).await?;
        Ok(Box::new(CountingReader {
            inner,
            bytes_read: Arc::clone(&self.bytes_read),
        }))
    }

    async fn head(&self, key: &str) -> Result<AudioMetadata, AudioStoreError> {
        self.inner.head(key).await
    }

    async fn delete(&self, key: &str) -> Result<(), AudioStoreError> {
        self.inner.delete(key).await
    }
}

#[derive(Clone)]
struct CapturingCorrector {
    calls: Arc<Mutex<Vec<Vec<u8>>>>,
}

#[async_trait]
impl Transcriber for CapturingCorrector {
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        _policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        self.calls.lock().unwrap().push(audio.bytes.to_vec());
        let words: Vec<Word> = "hello world hello world hello world hello world hello world"
            .split_whitespace()
            .enumerate()
            .map(|(index, word)| Word {
                id: Uuid::new_v4(),
                start_ms: index as u64 * 100,
                end_ms: index as u64 * 100 + 100,
                text: word.to_owned(),
                confidence: Some(1.0),
                estimated: false,
            })
            .collect();
        Ok(Transcript {
            language_evidence: None,
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            languages: Vec::new(),
            utterances: vec![Utterance {
                id: Uuid::new_v4(),
                start_ms: 0,
                end_ms: words.len() as u64 * 100,
                text: "hello world hello world hello world hello world hello world".into(),
                speaker: None,
                words,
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

fn turn_policy(turn_count: u32) -> Value {
    json!({"rolling_correction": {
        "enabled": true,
        "mode": "turn_count",
        "turn_count": turn_count
    }})
}

fn correction_turn(start_ms: u64, end_ms: u64) -> Utterance {
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    Utterance {
        id: Uuid::new_v4(),
        start_ms,
        end_ms,
        text: "helo world".into(),
        speaker: None,
        words: vec![
            Word {
                id: first,
                start_ms,
                end_ms: start_ms + (end_ms - start_ms) / 2,
                text: "helo".into(),
                confidence: Some(0.9),
                estimated: false,
            },
            Word {
                id: second,
                start_ms: start_ms + (end_ms - start_ms) / 2,
                end_ms,
                text: "world".into(),
                confidence: Some(0.9),
                estimated: false,
            },
        ],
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

fn handler(
    store: &Store,
    counting: &CountingStore,
    corrector: &CapturingCorrector,
) -> CorrectionHandler {
    let stores: HashMap<String, Arc<dyn AudioStore>> = HashMap::from([(
        "local".to_owned(),
        Arc::new(counting.clone()) as Arc<dyn AudioStore>,
    )]);
    CorrectionHandler {
        store: store.clone(),
        audio_stores: AudioStoreRegistry::new("local", stores).unwrap(),
        transcriber: Arc::new(corrector.clone()),
        filter_invented_text: true,
    }
}

async fn seed_cache(
    store: &Store,
    counting: &CountingStore,
    session: sap_domain::SessionId,
    pcm: &[i16],
) {
    const SEGMENT_SAMPLES: usize = 16_000;
    for (index, segment) in pcm.chunks(SEGMENT_SAMPLES).enumerate() {
        let start_sample = index as u64 * SEGMENT_SAMPLES as u64;
        let end_sample = start_sample + segment.len() as u64;
        let key = format!("sessions/{session}/cache/0/0/{start_sample:020}.pcm");
        let mut bytes = Vec::with_capacity(segment.len() * 2);
        for sample in segment {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let mut reader: &[u8] = &bytes;
        counting.put(&key, &mut reader).await.unwrap();
        store
            .add_session_audio_cache_segment(
                sap_server::auth::LOCAL_OWNER,
                session,
                0,
                0,
                start_sample,
                end_sample,
                &key,
                bytes.len() as i64,
            )
            .await
            .unwrap();
    }
}

async fn stream_decode_chunks(chunks: &[Vec<u8>]) -> Vec<i16> {
    let mut decoder = StreamingAudioDecoder::new().unwrap();
    let mut pcm = Vec::new();
    for chunk in chunks {
        decoder.push_into(chunk, &mut pcm).await.unwrap();
    }
    decoder.end_input();
    while let Some(samples) = decoder.next_pcm().await.unwrap() {
        pcm.extend(samples);
    }
    pcm
}

async fn add_chunks(
    store: &Store,
    counting: &CountingStore,
    session: sap_domain::SessionId,
    chunks: &[Vec<u8>],
) -> Vec<String> {
    let mut keys = Vec::new();
    for (index, chunk) in chunks.iter().enumerate() {
        let key = format!("sessions/{session}/chunks/0/0/{index:020}-test");
        let mut reader: &[u8] = chunk;
        counting.put(&key, &mut reader).await.unwrap();
        store
            .add_session_chunk(
                sap_server::auth::LOCAL_OWNER,
                session,
                0,
                0,
                index as u64,
                &key,
                chunk.len() as i64,
            )
            .await
            .unwrap();
        keys.push(key);
    }
    keys
}

async fn create_correction_session(
    store: &Store,
    media_type: &str,
    policy: Value,
) -> sap_domain::SessionId {
    let session = store
        .create_session(
            sap_server::auth::LOCAL_OWNER,
            "local",
            DraftMode::Server,
            media_type,
            policy,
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
    session
}

async fn correction_payloads(store: &Store, session: sap_domain::SessionId) -> Vec<Value> {
    let recording = store
        .get_recording_by_session(sap_server::auth::LOCAL_OWNER, session)
        .await
        .unwrap()
        .unwrap()
        .id;
    store
        .list_recording_events(sap_server::auth::LOCAL_OWNER, recording, 0, 100)
        .await
        .unwrap()
        .into_iter()
        .filter(|event| event.event_type == "correction")
        .map(|event| event.payload)
        .collect()
}

async fn reset_window(store: &Store, window_id: Uuid) {
    sqlx::query(
        "UPDATE correction_windows SET status = 'pending', lease_owner = NULL, \
         lease_expires_at = NULL, attempts = 0, spans = NULL WHERE id = $1",
    )
    .bind(window_id)
    .execute(store.pool())
    .await
    .unwrap();
}

async fn assert_cached_matches_fallback(media_type: &str, chunks: Vec<Vec<u8>>) {
    let (_guard, store, _db_lock) = test_store().await;
    let root = std::env::temp_dir().join(format!(
        "sap-correction-cache-parity-{media_type}-{}",
        Uuid::new_v4()
    ));
    let local = Arc::new(LocalAudioStore::new(&root));
    let counting = CountingStore::new(local.clone());
    let session = create_correction_session(&store, media_type, turn_policy(5)).await;
    add_chunks(&store, &counting, session, &chunks).await;
    let expected = stream_decode_chunks(&chunks).await;
    assert!(expected.len() >= 80_000);
    seed_cache(&store, &counting, session, &expected).await;
    let turns: Vec<Utterance> = (0..5)
        .map(|index| correction_turn(index * 1_000, index * 1_000 + 1_000))
        .collect();
    let windows = store
        .record_live_turns(sap_server::auth::LOCAL_OWNER, session, &turns)
        .await
        .unwrap();
    assert_eq!(windows.len(), 1);

    let cache_corrector = CapturingCorrector {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    counting.reset();
    let first_handler = handler(&store, &counting, &cache_corrector);
    assert!(
        first_handler
            .process_next("worker-cache", Duration::from_secs(10))
            .await
            .unwrap()
    );
    let cache_wavs = cache_corrector.calls.lock().unwrap().clone();
    assert_eq!(cache_wavs.len(), 1);
    assert!(
        counting
            .keys_read()
            .iter()
            .all(|key| key.contains("/cache/")),
        "cached correction must not read original chunks: {:?}",
        counting.keys_read()
    );
    let cache_bytes = counting.bytes_read();
    let total_cache_bytes: u64 = store
        .list_session_audio_cache(sap_server::auth::LOCAL_OWNER, session)
        .await
        .unwrap()
        .iter()
        .map(|segment| u64::try_from(segment.size_bytes).unwrap())
        .sum();
    assert!(
        cache_bytes < total_cache_bytes,
        "expected partial cache read"
    );
    let cache_events = correction_payloads(&store, session).await;
    assert_eq!(cache_events.len(), 1);
    let cache_spans = cache_events[0]["spans"].clone();
    assert!(!cache_spans.as_array().unwrap().is_empty());

    // Remove a middle cache segment and rerun the same window with a new worker:
    // correction must detect the gap and fall back to full decode with identical results.
    sqlx::query("DELETE FROM session_audio_cache WHERE session_id = $1 AND start_sample = 16000")
        .bind(session.0)
        .execute(store.pool())
        .await
        .unwrap();
    reset_window(&store, windows[0]).await;
    let fallback_corrector = CapturingCorrector {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    counting.reset();
    let restarted_handler = handler(&store, &counting, &fallback_corrector);
    assert!(
        restarted_handler
            .process_next("worker-fallback", Duration::from_secs(10))
            .await
            .unwrap()
    );
    let fallback_wavs = fallback_corrector.calls.lock().unwrap().clone();
    assert_eq!(fallback_wavs, cache_wavs);
    assert!(
        counting
            .keys_read()
            .iter()
            .any(|key| key.contains("/chunks/")),
        "gapped cache must fall back to original chunks"
    );
    let events = correction_payloads(&store, session).await;
    assert_eq!(events.len(), 2);
    assert_eq!(events[1]["spans"], cache_spans);
    assert_eq!(events[1]["window"], cache_events[0]["window"]);
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn cached_correction_matches_fallback_for_webm_opus() {
    let compressed =
        include_bytes!("../../../crates/sap-processing/tests/fixtures/batch_tone.webm");
    let chunks: Vec<Vec<u8>> = compressed.chunks(4096).map(<[u8]>::to_vec).collect();
    assert_cached_matches_fallback("audio/webm", chunks).await;
}

#[tokio::test]
async fn cached_correction_matches_fallback_for_pcm_wav() {
    let samples: Vec<i16> = (0..192_000_i32)
        .map(|index| ((index % 32_000) - 16_000) as i16)
        .collect();
    let wav = pcm16k_to_wav(&samples).unwrap();
    let chunks: Vec<Vec<u8>> = wav.chunks(48_000).map(<[u8]>::to_vec).collect();
    assert!(chunks.len() >= 2);
    assert!(chunks[0].starts_with(b"RIFF"));
    assert_cached_matches_fallback("audio/wav", chunks).await;
}

#[tokio::test]
async fn early_and_late_windows_read_about_the_same_cached_bytes() {
    let (_guard, store, _db_lock) = test_store().await;
    let root = std::env::temp_dir().join(format!("sap-correction-cache-long-{}", Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let counting = CountingStore::new(local);
    let session = create_correction_session(&store, "audio/webm", turn_policy(20)).await;
    const SECONDS: usize = 180;
    let pcm: Vec<i16> = (0..SECONDS * 16_000)
        .map(|index| (index % 500) as i16)
        .collect();
    seed_cache(&store, &counting, session, &pcm).await;
    let early_turns: Vec<Utterance> = (0..20)
        .map(|index| correction_turn(index * 1_000, index * 1_000 + 1_000))
        .collect();
    assert_eq!(
        store
            .record_live_turns(sap_server::auth::LOCAL_OWNER, session, &early_turns)
            .await
            .unwrap()
            .len(),
        1
    );
    let late_turns: Vec<Utterance> = (0..20)
        .map(|index| correction_turn(150_000 + index * 1_000, 151_000 + index * 1_000))
        .collect();
    assert_eq!(
        store
            .record_live_turns(sap_server::auth::LOCAL_OWNER, session, &late_turns)
            .await
            .unwrap()
            .len(),
        1
    );

    let early_corrector = CapturingCorrector {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    counting.reset();
    let early_handler = handler(&store, &counting, &early_corrector);
    assert!(
        early_handler
            .process_next("worker-early", Duration::from_secs(10))
            .await
            .unwrap()
    );
    let early_bytes = counting.bytes_read();
    let early_keys = counting.keys_read();
    assert!(early_bytes > 0);
    assert!(
        early_keys.iter().all(|key| key.contains("/cache/")),
        "{early_keys:?}"
    );

    // A fresh correction worker instance mid-session still reads only cache for the late window.
    let late_corrector = CapturingCorrector {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    counting.reset();
    let late_handler = handler(&store, &counting, &late_corrector);
    assert!(
        late_handler
            .process_next("worker-late", Duration::from_secs(10))
            .await
            .unwrap()
    );
    let late_bytes = counting.bytes_read();
    let late_keys = counting.keys_read();
    assert!(late_bytes > 0);
    assert!(
        late_keys.iter().all(|key| key.contains("/cache/")),
        "{late_keys:?}"
    );
    let total_cache_bytes = u64::try_from(SECONDS).unwrap() * 16_000 * 2;
    assert!(early_bytes < total_cache_bytes / 4);
    assert!(late_bytes < total_cache_bytes / 4);
    let diff = early_bytes.abs_diff(late_bytes);
    assert!(
        diff <= 2 * 16_000 * 2,
        "early={early_bytes} late={late_bytes} diff={diff}"
    );
    assert!(
        counting.get_calls() < SECONDS,
        "late window read {} objects",
        counting.get_calls()
    );
    let early_wav = early_corrector.calls.lock().unwrap()[0].clone();
    let late_wav = late_corrector.calls.lock().unwrap()[0].clone();
    assert_eq!(early_wav.len(), 44 + 20 * 16_000 * 2);
    assert_eq!(late_wav.len(), 44 + 20 * 16_000 * 2);
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn missing_tail_cache_falls_back_without_truncation() {
    let (_guard, store, _db_lock) = test_store().await;
    let root = std::env::temp_dir().join(format!("sap-correction-cache-tail-{}", Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let counting = CountingStore::new(local);
    let session = create_correction_session(&store, "audio/wav", turn_policy(5)).await;
    let samples: Vec<i16> = (0..96_000_i32)
        .map(|index| ((index % 32_000) - 16_000) as i16)
        .collect();
    let wav = pcm16k_to_wav(&samples).unwrap();
    let chunks: Vec<Vec<u8>> = wav.chunks(48_000).map(<[u8]>::to_vec).collect();
    add_chunks(&store, &counting, session, &chunks).await;
    let expected = stream_decode_chunks(&chunks).await;
    // Only cache the first 3 seconds; the 5 second window tail is missing.
    seed_cache(&store, &counting, session, &expected[..48_000]).await;
    let turns: Vec<Utterance> = (0..5)
        .map(|index| correction_turn(index * 1_000, index * 1_000 + 1_000))
        .collect();
    assert_eq!(
        store
            .record_live_turns(sap_server::auth::LOCAL_OWNER, session, &turns)
            .await
            .unwrap()
            .len(),
        1
    );
    let corrector = CapturingCorrector {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    counting.reset();
    let handler = handler(&store, &counting, &corrector);
    assert!(
        handler
            .process_next("worker-tail", Duration::from_secs(10))
            .await
            .unwrap()
    );
    let wavs = corrector.calls.lock().unwrap().clone();
    assert_eq!(wavs.len(), 1);
    assert_eq!(wavs[0], pcm16k_to_wav(&expected[..80_000]).unwrap());
    assert_eq!(wavs[0].len(), 44 + 80_000 * 2);
    assert!(
        counting
            .keys_read()
            .iter()
            .any(|key| key.contains("/chunks/")),
        "missing tail must fall back to full chunk decode"
    );
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn corrupt_cache_segment_length_falls_back_to_full_decode() {
    let (_guard, store, _db_lock) = test_store().await;
    let root =
        std::env::temp_dir().join(format!("sap-correction-cache-corrupt-{}", Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let counting = CountingStore::new(local);
    let session = create_correction_session(&store, "audio/wav", turn_policy(5)).await;
    let samples: Vec<i16> = (0..96_000_i32)
        .map(|index| ((index % 32_000) - 16_000) as i16)
        .collect();
    let wav = pcm16k_to_wav(&samples).unwrap();
    let chunks: Vec<Vec<u8>> = wav.chunks(48_000).map(<[u8]>::to_vec).collect();
    add_chunks(&store, &counting, session, &chunks).await;
    let expected = stream_decode_chunks(&chunks).await;
    seed_cache(&store, &counting, session, &expected).await;
    let corrupt_key = format!("sessions/{session}/cache/0/0/{:020}.pcm", 0);
    let mut reader: &[u8] = &[0_u8; 100];
    counting.put(&corrupt_key, &mut reader).await.unwrap();
    let turns: Vec<Utterance> = (0..5)
        .map(|index| correction_turn(index * 1_000, index * 1_000 + 1_000))
        .collect();
    store
        .record_live_turns(sap_server::auth::LOCAL_OWNER, session, &turns)
        .await
        .unwrap();
    let corrector = CapturingCorrector {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    counting.reset();
    let handler = handler(&store, &counting, &corrector);
    assert!(
        handler
            .process_next("worker-corrupt", Duration::from_secs(10))
            .await
            .unwrap()
    );
    let wavs = corrector.calls.lock().unwrap().clone();
    assert_eq!(wavs, vec![pcm16k_to_wav(&expected[..80_000]).unwrap()]);
    assert!(
        counting
            .keys_read()
            .iter()
            .any(|key| key.contains("/chunks/"))
    );
    let _ = tokio::fs::remove_dir_all(root).await;
}

fn empty_provisional() -> Transcript {
    Transcript {
        language_evidence: None,
        status: TranscriptStatus::Provisional,
        language: None,
        languages: Vec::new(),
        utterances: Vec::new(),
        model_provenance: Vec::new(),
        skipped_speaker_ids: Vec::new(),
        warnings: Vec::new(),
        skipped_audio_ms: 0,
        speech_disagreements: Vec::new(),
        second_check_model_ms: None,
        invented_text_removed: Default::default(),
    }
}

#[tokio::test]
async fn partially_cached_multitrack_sessions_fall_back_for_chunks_and_provisional_tracks() {
    let (_guard, store, _db_lock) = test_store().await;
    let root = std::env::temp_dir().join(format!("sap-correction-cache-tracks-{}", Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let counting = CountingStore::new(local);
    let samples: Vec<i16> = (32_000..112_000_i32)
        .map(|index| ((index % 32_000) - 16_000) as i16)
        .collect();
    let wav = pcm16k_to_wav(&samples).unwrap();
    let chunks: Vec<Vec<u8>> = wav.chunks(48_000).map(<[u8]>::to_vec).collect();
    let expected = stream_decode_chunks(&chunks).await;
    let turns: Vec<Utterance> = (0..5)
        .map(|index| correction_turn(index * 1_000, index * 1_000 + 1_000))
        .collect();

    // Case 1: provisional transcript reveals an uncached second track.
    let provisional_session = create_correction_session(&store, "audio/wav", turn_policy(5)).await;
    add_chunks(&store, &counting, provisional_session, &chunks).await;
    seed_cache(&store, &counting, provisional_session, &expected).await;
    store
        .publish_provisional_transcript_track(
            sap_server::auth::LOCAL_OWNER,
            provisional_session,
            1,
            0,
            0,
            &empty_provisional(),
        )
        .await
        .unwrap();
    store
        .record_live_turns(sap_server::auth::LOCAL_OWNER, provisional_session, &turns)
        .await
        .unwrap();
    let provisional_corrector = CapturingCorrector {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    counting.reset();
    let provisional_handler = handler(&store, &counting, &provisional_corrector);
    assert!(
        provisional_handler
            .process_next("worker-provisional-multitrack", Duration::from_secs(10))
            .await
            .unwrap()
    );
    assert_eq!(
        provisional_corrector.calls.lock().unwrap()[0],
        pcm16k_to_wav(&expected[..80_000]).unwrap()
    );
    assert!(
        counting
            .keys_read()
            .iter()
            .any(|key| key.contains("/chunks/")),
        "provisional second track must force fallback"
    );

    // Case 2: session_chunks reveals an uncached second track.
    let chunk_session = create_correction_session(&store, "audio/wav", turn_policy(5)).await;
    add_chunks(&store, &counting, chunk_session, &chunks).await;
    let extra_key = format!("sessions/{chunk_session}/chunks/1/0/00000000000000000000-test");
    let mut reader: &[u8] = &chunks[0];
    counting.put(&extra_key, &mut reader).await.unwrap();
    store
        .add_session_chunk(
            sap_server::auth::LOCAL_OWNER,
            chunk_session,
            1,
            0,
            0,
            &extra_key,
            chunks[0].len() as i64,
        )
        .await
        .unwrap();
    seed_cache(&store, &counting, chunk_session, &expected).await;
    store
        .record_live_turns(sap_server::auth::LOCAL_OWNER, chunk_session, &turns)
        .await
        .unwrap();
    let chunk_corrector = CapturingCorrector {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    counting.reset();
    let chunk_handler = handler(&store, &counting, &chunk_corrector);
    assert!(
        chunk_handler
            .process_next("worker-chunk-multitrack", Duration::from_secs(10))
            .await
            .unwrap()
    );
    assert_eq!(
        chunk_corrector.calls.lock().unwrap()[0],
        pcm16k_to_wav(&expected[..80_000]).unwrap()
    );
    assert!(
        counting
            .keys_read()
            .iter()
            .any(|key| key.contains("/chunks/")),
        "session_chunks second track must force fallback"
    );
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[derive(Clone)]
struct FailingCacheStore {
    inner: Arc<LocalAudioStore>,
}

#[async_trait]
impl AudioStore for FailingCacheStore {
    async fn put(
        &self,
        key: &str,
        reader: &mut (dyn AsyncRead + Unpin + Send),
    ) -> Result<AudioMetadata, AudioStoreError> {
        if key.contains("/cache/") {
            return Err(AudioStoreError::Io(io::Error::other("cache write failed")));
        }
        self.inner.put(key, reader).await
    }

    async fn get(&self, key: &str) -> Result<ByteStream, AudioStoreError> {
        self.inner.get(key).await
    }

    async fn head(&self, key: &str) -> Result<AudioMetadata, AudioStoreError> {
        self.inner.head(key).await
    }

    async fn delete(&self, key: &str) -> Result<(), AudioStoreError> {
        self.inner.delete(key).await
    }
}

#[tokio::test]
async fn live_audio_continues_when_cache_write_fails() {
    let (_guard, store, _db_lock) = test_store().await;
    let root = std::env::temp_dir().join(format!("sap-correction-cache-fail-{}", Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let failing = Arc::new(FailingCacheStore {
        inner: local.clone(),
    });
    let session = create_correction_session(&store, "audio/wav", turn_policy(50)).await;
    let base = start_server(state(&store, failing).await).await;
    let mut socket = connect(&base.0, session).await;
    let samples = vec![1_i16; 16_000];
    let wav = pcm16k_to_wav(&samples).unwrap();
    let split = wav.len() / 2;
    send_chunk(&mut socket, 0, 0, 0, &wav[..split]).await;
    send_chunk(&mut socket, 0, 0, 1, &wav[split..]).await;
    wait_processed(&store, session, 16_000).await;
    let tracks = store
        .get_session_provisional_transcripts(sap_server::auth::LOCAL_OWNER, session)
        .await
        .unwrap();
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].transcript.utterances[0].text, "live");
    assert!(
        store
            .list_session_audio_cache(sap_server::auth::LOCAL_OWNER, session)
            .await
            .unwrap()
            .is_empty()
    );
    base.1.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

fn rss_kb() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status.lines().find_map(|line| {
                line.strip_prefix("VmRSS:")
                    .and_then(|value| value.split_whitespace().next())
                    .and_then(|value| value.parse().ok())
            })
        })
        .unwrap_or(0)
}

#[tokio::test]
#[ignore = "manual 3-hour synthetic cache measurement; run with --ignored --nocapture"]
async fn three_hour_synthetic_cache_measurement() {
    let (_guard, store, _db_lock) = test_store().await;
    let root = std::env::temp_dir().join(format!("sap-correction-cache-3h-{}", Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let counting = CountingStore::new(local);
    let session = create_correction_session(
        &store,
        "audio/webm",
        json!({"rolling_correction": {
            "enabled": true,
            "mode": "window_lifetime",
            "window_lifetime_seconds": 30
        }}),
    )
    .await;
    const SEGMENT_SAMPLES: u64 = 160_000;
    const SEGMENTS: u64 = 1080;
    let shared_key = format!("sessions/{session}/cache/0/0/{:020}.pcm", 0);
    let samples = vec![7_i16; usize::try_from(SEGMENT_SAMPLES).unwrap()];
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for sample in &samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    let mut reader: &[u8] = &bytes;
    counting.put(&shared_key, &mut reader).await.unwrap();
    let seed_start = std::time::Instant::now();
    for index in 0..SEGMENTS {
        let start = index * SEGMENT_SAMPLES;
        let end = start + SEGMENT_SAMPLES;
        store
            .add_session_audio_cache_segment(
                sap_server::auth::LOCAL_OWNER,
                session,
                0,
                0,
                start,
                end,
                &shared_key,
                320_000,
            )
            .await
            .unwrap();
    }
    eprintln!(
        "synthetic 3h seed: {SEGMENTS} segments in {:?}",
        seed_start.elapsed()
    );
    for (label, start_ms) in [
        ("early", 0_u64),
        ("mid", 3_600_000_u64),
        ("late", 10_740_000_u64),
    ] {
        let turns: Vec<Utterance> = (0..30)
            .map(|index| {
                correction_turn(start_ms + index * 1_000, start_ms + index * 1_000 + 1_000)
            })
            .collect();
        let windows = store
            .record_live_turns(sap_server::auth::LOCAL_OWNER, session, &turns)
            .await
            .unwrap();
        assert_eq!(windows.len(), 1, "{label} window");
    }
    let corrector = CapturingCorrector {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    let handler = handler(&store, &counting, &corrector);
    for (label, start_ms) in [
        ("early", 0_u64),
        ("mid", 3_600_000_u64),
        ("late", 10_740_000_u64),
    ] {
        counting.reset();
        let rss_before = rss_kb();
        let started = std::time::Instant::now();
        assert!(
            handler
                .process_next("worker-3h", Duration::from_secs(10))
                .await
                .unwrap()
        );
        let elapsed = started.elapsed();
        let rss_after = rss_kb();
        let query_started = std::time::Instant::now();
        let rows = store
            .list_session_audio_cache_range(
                sap_server::auth::LOCAL_OWNER,
                session,
                0,
                0,
                start_ms.saturating_mul(16),
                (start_ms + 30_000).saturating_mul(16),
            )
            .await
            .unwrap();
        let query_elapsed = query_started.elapsed();
        eprintln!(
            "synthetic 3h window {label}: process={elapsed:?} metadata_query={query_elapsed:?} rows={} object_reads={} bytes_read={} rss={}KB->{}KB",
            rows.len(),
            counting.get_calls(),
            counting.bytes_read(),
            rss_before,
            rss_after
        );
        corrector.calls.lock().unwrap().clear();
    }
    let recording = store
        .get_recording_by_session(sap_server::auth::LOCAL_OWNER, session)
        .await
        .unwrap()
        .unwrap()
        .id;
    store
        .delete_recording(sap_server::auth::LOCAL_OWNER, recording)
        .await
        .unwrap();
    let _ = tokio::fs::remove_dir_all(root).await;
}
