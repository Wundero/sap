use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{DraftMode, Transcript, TranscriptStatus, Utterance};
use sap_processing::{
    AudioInput, StreamEvent, StreamingSession, TranscribeError, TranscribePolicy, Transcriber,
};
use sap_server::api;
use sap_store::Store;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

#[derive(Default)]
struct FakeState {
    sessions: Mutex<Vec<(usize, usize)>>,
    opened: AtomicUsize,
}

struct FakeStreaming {
    state: Arc<FakeState>,
}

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
        let id = self.state.opened.fetch_add(1, Ordering::SeqCst) + 1;
        self.state.sessions.lock().unwrap().push((id, 0));
        Ok(Box::new(FakeStreamSession {
            id,
            state: Arc::clone(&self.state),
            pushes: 0,
        }))
    }
}

struct FakeStreamSession {
    id: usize,
    state: Arc<FakeState>,
    pushes: usize,
}

#[async_trait]
impl StreamingSession for FakeStreamSession {
    async fn push_pcm(&mut self, pcm: &[i16]) -> Result<Vec<StreamEvent>, TranscribeError> {
        self.pushes += 1;
        let mut sessions = self.state.sessions.lock().unwrap();
        let entry = sessions
            .iter_mut()
            .find(|(id, _)| *id == self.id)
            .expect("session entry");
        entry.1 += pcm.len();
        let total = entry.1;
        Ok(vec![StreamEvent::Partial {
            text: format!("session {} samples {} push {}", self.id, total, self.pushes),
        }])
    }

    async fn finish(&mut self) -> Result<Vec<StreamEvent>, TranscribeError> {
        Ok(Vec::new())
    }
}

async fn setup() -> (
    Store,
    String,
    tokio::task::JoinHandle<()>,
    std::path::PathBuf,
    sqlx::pool::PoolConnection<sqlx::Postgres>,
) {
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
    let root = std::env::temp_dir().join(format!("sap-live-stream-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let state = api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        shutdown: Default::default(),
        store: store.clone(),
        auth,
        audio_stores: AudioStoreRegistry::new("local", stores).unwrap(),
        speaker_sources: Default::default(),
        embedder: None,
        live_transcriber: Some(Arc::new(FakeStreaming {
            state: Arc::new(FakeState::default()),
        })),
        pipeline: None,
        cluster: None,
        tts: None,
        agent: None,
        acoustic_wake: None,
        models: None,
        compliance: Default::default(),
        scheduling: Default::default(),
        audit: Default::default(),
        settings: Default::default(),
        email: None,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, api::router(state)).await.unwrap();
    });
    (store, format!("ws://{address}"), server, root, db_lock)
}

async fn create_session(store: &Store) -> sap_domain::SessionId {
    store
        .create_session(
            sap_server::auth::LOCAL_OWNER,
            "local",
            DraftMode::Server,
            "audio/wav",
            json!({}),
        )
        .await
        .unwrap()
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

async fn connect(
    base: &str,
    session: sap_domain::SessionId,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    let (mut socket, _) =
        tokio_tungstenite::connect_async(format!("{base}/v1/sessions/{session}/stream"))
            .await
            .unwrap();
    // Consume snapshot.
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

#[tokio::test]
async fn streaming_reports_expected_languages_ignored() {
    let (store, base, server, root, _lock) = setup().await;
    let session = store
        .create_session(
            sap_server::auth::LOCAL_OWNER,
            "local",
            DraftMode::Server,
            "audio/wav",
            json!({
                "expected_languages": ["en", "es"],
                "keyterms": ["secret-stream-term"],
                "prompt": "secret prompt"
            }),
        )
        .await
        .unwrap();
    let mut socket = connect(&base, session).await;
    let wav = wav_bytes(16_000);
    let frame = sap_server::upload::encode_chunk(0, 0, 0, &wav);
    socket.send(Message::binary(frame)).await.unwrap();
    let update = next_transcript(&mut socket).await;
    let warnings = update["transcript"]["warnings"].as_array().unwrap();
    let expected = [
        "live streaming does not support expected_languages; expected_languages ignored",
        "live streaming does not support keyterm biasing; keyterms ignored",
        "live streaming does not support prompts; prompt ignored",
    ];
    for warning in expected {
        assert!(
            warnings.iter().any(|value| value.as_str() == Some(warning)),
            "{update}"
        );
    }
    assert!(!update.to_string().contains("secret"));
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn streaming_model_carries_state_and_replaces_partial_text() {
    let (store, base, server, root, _lock) = setup().await;
    let session = create_session(&store).await;
    let mut socket = connect(&base, session).await;
    let wav = wav_bytes(32_000);
    let split = 44 + 16_000;
    let frame0 = sap_server::upload::encode_chunk(0, 0, 0, &wav[..split]);
    socket.send(Message::binary(frame0)).await.unwrap();
    let first = next_transcript(&mut socket).await;
    assert_eq!(first["stream_id"], 0);
    assert_eq!(first["channel_index"], 0);
    assert_eq!(
        first["transcript"]["utterances"][0]["text"],
        "session 1 samples 6912 push 1"
    );
    assert_eq!(
        first["transcript"]["utterances"].as_array().unwrap().len(),
        1
    );

    let frame1 = sap_server::upload::encode_chunk(0, 0, 1, &wav[split..]);
    socket.send(Message::binary(frame1)).await.unwrap();
    let second = next_transcript(&mut socket).await;
    assert_eq!(
        second["transcript"]["utterances"][0]["text"],
        "session 1 samples 16000 push 2"
    );
    assert_eq!(
        second["transcript"]["utterances"].as_array().unwrap().len(),
        1
    );
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn streams_and_channels_decode_independently() {
    let (store, base, server, root, _lock) = setup().await;
    let session = create_session(&store).await;
    let mut socket = connect(&base, session).await;
    let wav = wav_bytes(16_000);

    let frame_a = sap_server::upload::encode_chunk(1, 2, 0, &wav);
    socket.send(Message::binary(frame_a)).await.unwrap();
    let first = next_transcript(&mut socket).await;
    assert_eq!(first["stream_id"], 1);
    assert_eq!(first["channel_index"], 2);
    assert_eq!(
        first["transcript"]["utterances"][0]["text"],
        "session 1 samples 8000 push 1"
    );

    let frame_b = sap_server::upload::encode_chunk(1, 0, 0, &wav);
    socket.send(Message::binary(frame_b)).await.unwrap();
    let second = next_transcript(&mut socket).await;
    assert_eq!(second["stream_id"], 1);
    assert_eq!(second["channel_index"], 0);
    assert_eq!(
        second["transcript"]["utterances"][0]["text"],
        "session 2 samples 8000 push 1"
    );

    let tracks = store
        .get_session_provisional_transcripts(sap_server::auth::LOCAL_OWNER, session)
        .await
        .unwrap();
    assert_eq!(tracks.len(), 2);
    let channel2 = tracks
        .iter()
        .find(|track| track.stream_id == Some(1) && track.channel_index == Some(2))
        .unwrap();
    let channel0 = tracks
        .iter()
        .find(|track| track.stream_id == Some(1) && track.channel_index == Some(0))
        .unwrap();
    assert_eq!(
        channel2.transcript.utterances[0].text,
        "session 1 samples 8000 push 1"
    );
    assert_eq!(
        channel0.transcript.utterances[0].text,
        "session 2 samples 8000 push 1"
    );
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn reconnect_neither_repeats_nor_loses_text() {
    let (store, base, server, root, _lock) = setup().await;
    let session = create_session(&store).await;
    let wav = wav_bytes(32_000);
    let split = 44 + 16_000;
    let mut socket = connect(&base, session).await;
    let frame0 = sap_server::upload::encode_chunk(0, 0, 0, &wav[..split]);
    socket.send(Message::binary(frame0)).await.unwrap();
    let first = next_transcript(&mut socket).await;
    assert_eq!(
        first["transcript"]["utterances"][0]["text"],
        "session 1 samples 6912 push 1"
    );
    drop(socket);
    tokio::time::sleep(Duration::from_millis(100)).await;

    let mut reconnected = connect(&base, session).await;
    let frame1 = sap_server::upload::encode_chunk(0, 0, 1, &wav[split..]);
    reconnected.send(Message::binary(frame1)).await.unwrap();
    let second = next_transcript(&mut reconnected).await;
    let utterances = second["transcript"]["utterances"].as_array().unwrap();
    assert_eq!(utterances.len(), 2);
    assert_eq!(utterances[0]["text"], "session 1 samples 6912 push 1");
    assert_eq!(utterances[1]["text"], "session 2 samples 9088 push 1");
    assert_eq!(utterances[0]["start_ms"], 0);
    assert_eq!(utterances[0]["end_ms"], 432);
    assert_eq!(utterances[1]["start_ms"], 432);
    assert_eq!(utterances[1]["end_ms"], 1000);

    let tracks = store
        .get_session_provisional_transcripts(sap_server::auth::LOCAL_OWNER, session)
        .await
        .unwrap();
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].processed_samples, Some(16_000));
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn compressed_reconnect_keeps_streaming_without_loss() {
    let (store, base, server, root, _lock) = setup().await;
    let compressed =
        include_bytes!("../../../crates/sap-processing/tests/fixtures/batch_tone.webm");
    let expected = sap_processing::decode_pcm16k(compressed, "audio/webm")
        .await
        .unwrap();
    let session = store
        .create_session(
            sap_server::auth::LOCAL_OWNER,
            "local",
            DraftMode::Server,
            "audio/webm",
            json!({}),
        )
        .await
        .unwrap();
    let split = compressed.len() / 2;
    let mut socket = connect(&base, session).await;
    let frame0 = sap_server::upload::encode_chunk(0, 0, 0, &compressed[..split]);
    socket.send(Message::binary(frame0)).await.unwrap();
    let first = next_transcript(&mut socket).await;
    assert!(
        first["transcript"]["utterances"][0]["text"]
            .as_str()
            .is_some_and(|text| text.starts_with("session 1 samples ")),
        "{first}"
    );
    drop(socket);
    tokio::time::sleep(Duration::from_millis(100)).await;

    let mut reconnected = connect(&base, session).await;
    let frame1 = sap_server::upload::encode_chunk(0, 0, 1, &compressed[split..]);
    reconnected.send(Message::binary(frame1)).await.unwrap();
    let second = next_transcript(&mut reconnected).await;
    let utterances = second["transcript"]["utterances"].as_array().unwrap();
    assert!(
        utterances.iter().any(|utterance| utterance["text"]
            .as_str()
            .is_some_and(|text| text.starts_with("session 2 samples "))),
        "{second}"
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let tracks = store
            .get_session_provisional_transcripts(sap_server::auth::LOCAL_OWNER, session)
            .await
            .unwrap();
        if tracks.first().and_then(|track| track.processed_samples)
            == Some(u64::try_from(expected.len()).unwrap())
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for processed samples {:?}",
            tracks.first().map(|track| track.processed_samples)
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn reconnect_past_old_cap_keeps_absolute_offset() {
    let (store, base, server, root, _lock) = setup().await;
    let session = create_session(&store).await;
    // 20,000,000 samples = 1,250,000 ms, past the old 1,000,000 ms cap.
    store
        .publish_provisional_transcript_track(
            sap_server::auth::LOCAL_OWNER,
            session,
            0,
            0,
            20_000_000,
            &Transcript {
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                language_evidence: None,
                status: TranscriptStatus::Provisional,
                language: None,
                utterances: vec![Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 1_250_000,
                    end_ms: 1_250_000,
                    text: "earlier".into(),
                    speaker: None,
                    words: Vec::new(),
                    agreement_score: None,
                    confidence_score: None,
                    flag_reasons: Vec::new(),
                    flagged_for_review: false,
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
                languages: Vec::new(),
            },
        )
        .await
        .unwrap();
    let mut socket = connect(&base, session).await;
    let wav = wav_bytes(16_000);
    let frame = sap_server::upload::encode_chunk(0, 0, 0, &wav);
    socket.send(Message::binary(frame)).await.unwrap();
    let update = next_transcript(&mut socket).await;
    let utterances = update["transcript"]["utterances"].as_array().unwrap();
    assert_eq!(utterances.len(), 2);
    assert_eq!(utterances[0]["text"], "earlier");
    assert_eq!(utterances[1]["text"], "session 1 samples 8000 push 1");
    assert_eq!(utterances[1]["start_ms"], 1_250_000);
    assert_eq!(utterances[1]["end_ms"], 1_250_500);
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn track_publish_supersedes_legacy_null_track_row() {
    let (store, _base, server, root, _lock) = setup().await;
    let session = create_session(&store).await;
    let legacy = Transcript {
        invented_text_removed: Default::default(),
        skipped_audio_ms: 0,
        speech_disagreements: Vec::new(),
        second_check_model_ms: None,
        language_evidence: None,
        status: TranscriptStatus::Provisional,
        language: None,
        utterances: vec![Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms: 0,
            end_ms: 500,
            text: "legacy".into(),
            speaker: None,
            words: Vec::new(),
            agreement_score: None,
            confidence_score: None,
            flag_reasons: Vec::new(),
            flagged_for_review: false,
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
        languages: Vec::new(),
    };
    store
        .publish_provisional_transcript(sap_server::auth::LOCAL_OWNER, session, &legacy)
        .await
        .unwrap();
    let current = Transcript {
        invented_text_removed: Default::default(),
        skipped_audio_ms: 0,
        speech_disagreements: Vec::new(),
        second_check_model_ms: None,
        language_evidence: None,
        status: TranscriptStatus::Provisional,
        language: Some("en".into()),
        utterances: vec![Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms: 0,
            end_ms: 1_000,
            text: "current".into(),
            speaker: None,
            words: Vec::new(),
            agreement_score: None,
            confidence_score: None,
            flag_reasons: Vec::new(),
            flagged_for_review: false,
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
        languages: Vec::new(),
    };
    store
        .publish_provisional_transcript_track(
            sap_server::auth::LOCAL_OWNER,
            session,
            0,
            0,
            16_000,
            &current,
        )
        .await
        .unwrap();
    let tracks = store
        .get_session_provisional_transcripts(sap_server::auth::LOCAL_OWNER, session)
        .await
        .unwrap();
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].stream_id, Some(0));
    assert_eq!(tracks[0].channel_index, Some(0));
    assert_eq!(tracks[0].processed_samples, Some(16_000));
    assert_eq!(tracks[0].transcript.utterances[0].text, "current");
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

fn wav_bytes(data_len: u32) -> Vec<u8> {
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
