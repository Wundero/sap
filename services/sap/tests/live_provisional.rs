use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{DraftMode, Transcript, TranscriptStatus, Utterance};
use sap_processing::{AudioInput, ModelInfo, TranscribeError, TranscribePolicy, Transcriber};
use sap_server::api;
use sap_store::Store;
use serde_json::json;
use tokio_tungstenite::tungstenite::Message;

struct FakeLiveTranscriber;

#[async_trait]
impl Transcriber for FakeLiveTranscriber {
    async fn transcribe(
        &self,
        _audio: AudioInput<'_>,
        _policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        Ok(Transcript {
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            utterances: vec![Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms: 100,
                text: "live".into(),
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
            warnings: vec!["live model does not support keyterm biasing; keyterms ignored".into()],
            languages: Vec::new(),
        })
    }

    fn models(&self) -> Vec<ModelInfo> {
        vec![ModelInfo::new("fake-live", "1")]
    }
}

struct CapturingLiveTranscriber {
    seen: Arc<std::sync::Mutex<Option<TranscribePolicy>>>,
}

#[async_trait]
impl Transcriber for CapturingLiveTranscriber {
    async fn transcribe(
        &self,
        _audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        *self.seen.lock().unwrap() = Some(policy.clone());
        Ok(Transcript {
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            utterances: vec![Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms: 100,
                text: "live under § 5 cf.".into(),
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
        })
    }
}

#[tokio::test]
async fn server_mode_publishes_provisional_transcript_over_websocket() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424242)")
        .execute(&mut *db_lock)
        .await
        .unwrap();
    let auth = sap_server::auth::AuthService::for_local_tests(store.clone())
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("sap-live-test-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local.clone() as Arc<dyn AudioStore>)]);
    let session = store
        .create_session(
            sap_server::auth::LOCAL_OWNER,
            "local",
            DraftMode::Server,
            "audio/wav",
            json!({"keyterms": ["live"]}),
        )
        .await
        .unwrap();
    let app = api::router(api::AppState {
        speech_second_check: Default::default(),
        cluster: None,
        shutdown: Default::default(),
        store: store.clone(),
        auth: auth.clone(),
        audio_stores: AudioStoreRegistry::new("local", stores).unwrap(),
        speaker_sources: Default::default(),
        embedder: None,
        live_transcriber: Some(Arc::new(FakeLiveTranscriber)),
        pipeline: None,
        tts: None,
        agent: None,
        acoustic_wake: None,
        models: None,
        compliance: Default::default(),
        audit: Default::default(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (mut socket, _) =
        tokio_tungstenite::connect_async(format!("ws://{address}/v1/sessions/{session}/stream"))
            .await
            .unwrap();

    let wav = wav_bytes();
    let frame = sap_server::upload::encode_chunk(0, 0, 0, &wav);
    socket.send(Message::binary(frame)).await.unwrap();

    let mut transcript = None;
    while transcript.is_none() {
        let message = next_json(&mut socket).await;
        if message["type"] == "transcript" {
            transcript = Some(message["transcript"].clone());
        }
    }
    assert_eq!(transcript.as_ref().unwrap()["status"], "provisional");
    assert_eq!(
        transcript.as_ref().unwrap()["utterances"][0]["text"],
        "live"
    );
    assert_eq!(
        transcript.as_ref().unwrap()["model_provenance"][0]["model"],
        "fake-live"
    );
    assert_eq!(
        transcript.as_ref().unwrap()["model_provenance"][0]["purpose"],
        "asr"
    );
    assert_eq!(
        transcript.as_ref().unwrap()["model_provenance"][0]["status"],
        "succeeded"
    );
    assert_eq!(
        transcript.as_ref().unwrap()["utterances"][0]["keyterms"][0]["key"],
        "live"
    );
    assert_eq!(
        transcript.as_ref().unwrap()["utterances"][0]["keyterms"][0]["start_index"],
        0
    );
    assert_eq!(
        transcript.as_ref().unwrap()["warnings"],
        json!(["live model does not support keyterm biasing; keyterms ignored"])
    );

    let stored = store
        .get_session_provisional_transcript(sap_server::auth::LOCAL_OWNER, session)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.status, TranscriptStatus::Provisional);
    assert_eq!(stored.utterances[0].keyterms.len(), 1);
    assert_eq!(stored.utterances[0].keyterms[0].key, "live");
    assert_eq!(
        stored.warnings,
        vec!["live model does not support keyterm biasing; keyterms ignored".to_owned()]
    );
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn live_window_resolves_mode_and_applies_find_replace() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424242)")
        .execute(&mut *db_lock)
        .await
        .unwrap();
    let auth = sap_server::auth::AuthService::for_local_tests(store.clone())
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("sap-live-mode-test-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local.clone() as Arc<dyn AudioStore>)]);
    let session = store
        .create_session(
            sap_server::auth::LOCAL_OWNER,
            "local",
            DraftMode::Server,
            "audio/wav",
            json!({
                "mode": "legal",
                "find_replace": [{"key": "§", "value": "Section", "replace": true}]
            }),
        )
        .await
        .unwrap();
    let seen = Arc::new(std::sync::Mutex::new(None));
    let app = api::router(api::AppState {
        speech_second_check: Default::default(),
        cluster: None,
        shutdown: Default::default(),
        store: store.clone(),
        auth: auth.clone(),
        audio_stores: AudioStoreRegistry::new("local", stores).unwrap(),
        speaker_sources: Default::default(),
        embedder: None,
        live_transcriber: Some(Arc::new(CapturingLiveTranscriber { seen: seen.clone() })),
        pipeline: None,
        tts: None,
        agent: None,
        acoustic_wake: None,
        models: None,
        compliance: Default::default(),
        audit: Default::default(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (mut socket, _) =
        tokio_tungstenite::connect_async(format!("ws://{address}/v1/sessions/{session}/stream"))
            .await
            .unwrap();

    let frame = sap_server::upload::encode_chunk(0, 0, 0, &wav_bytes());
    socket.send(Message::binary(frame)).await.unwrap();

    let mut transcript = None;
    while transcript.is_none() {
        let message = next_json(&mut socket).await;
        if message["type"] == "transcript" {
            transcript = Some(message["transcript"].clone());
        }
    }
    assert_eq!(
        transcript.as_ref().unwrap()["utterances"][0]["text"],
        "live under Section 5 cf."
    );
    let keyterms = transcript.as_ref().unwrap()["utterances"][0]["keyterms"]
        .as_array()
        .unwrap();
    let section = keyterms.iter().find(|entry| entry["key"] == "§").unwrap();
    assert_eq!(section["value"], "Section");
    assert_eq!(section["replaced"], true);
    let compare = keyterms.iter().find(|entry| entry["key"] == "cf.").unwrap();
    assert_eq!(compare["value"], "compare");
    assert_eq!(compare["replaced"], false);

    let captured = seen.lock().unwrap().clone().expect("policy captured");
    assert_eq!(
        captured.prompt.as_deref(),
        Some("Legal domain: transcribe case law and citations precisely.")
    );
    assert!(
        captured.keyterms.as_ref().is_some_and(
            |terms| terms.contains(&sap_domain::KeytermEntry::Plain("subpoena".into()))
        )
    );
    assert!(captured.mode.is_none());

    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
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
    let data_len: u32 = 16000; // 0.5s mono 16-bit at 16kHz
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
