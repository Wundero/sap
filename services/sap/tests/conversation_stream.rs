use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{Transcript, TranscriptStatus, Utterance};
use sap_processing::{AudioInput, TranscribeError, TranscribePolicy, Transcriber};
use sap_server::agent::AgentService;
use sap_server::api;
use sap_server::tts::TtsService;
use sap_store::Store;
use tokio_tungstenite::tungstenite::Message;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct FakeLive;

#[async_trait]
impl Transcriber for FakeLive {
    async fn transcribe(
        &self,
        _audio: AudioInput<'_>,
        _policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        Ok(Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            language_evidence: None,
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            utterances: vec![Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms: 100,
                text: "hey there".into(),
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
async fn conversation_ws_wakes_answers_and_streams_audio() {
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
    let root = std::env::temp_dir().join(format!("sap-conv-ws-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let llm = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"Hello back\"}}]}\n\ndata: [DONE]\n\n",
                ),
        )
        .mount(&llm)
        .await;
    let tts = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/audio/speech"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"spoken".to_vec()))
        .mount(&tts)
        .await;
    let app = api::router(api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        cluster: None,
        shutdown: Default::default(),
        store: store.clone(),
        auth: auth.clone(),
        audio_stores: AudioStoreRegistry::new("local", stores).unwrap(),
        speaker_sources: Default::default(),
        embedder: None,
        live_transcriber: Some(Arc::new(FakeLive)),
        pipeline: None,
        tts: Some(Arc::new(TtsService::new(
            Some(tts.uri()),
            None,
            "default".into(),
        ))),
        agent: Some(Arc::new(AgentService::new(
            llm.uri(),
            "test".into(),
            None,
            "system".into(),
        ))),
        acoustic_wake: None,
        models: None,
        compliance: Default::default(),
        scheduling: Default::default(),
        audit: Default::default(),
        settings: Default::default(),
        email: None,
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    let conversation: serde_json::Value = client
        .post(format!("http://{address}/v1/conversations"))
        .json(&serde_json::json!({
            "wake_phrases": ["hey"],
            "end_of_thought_silence_ms": 200,
            "language": "en"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = conversation["id"].as_str().unwrap();
    let (mut socket, _) =
        tokio_tungstenite::connect_async(format!("ws://{address}/v1/conversations/{id}/stream"))
            .await
            .unwrap();
    let frame = sap_server::upload::encode_chunk(0, 0, 0, &wav_bytes());
    socket.send(Message::binary(frame)).await.unwrap();

    let mut saw_transcript = false;
    let mut saw_wake = false;
    let mut saw_assistant = false;
    let mut saw_audio = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline
        && !(saw_transcript && saw_wake && saw_assistant && saw_audio)
    {
        let message = tokio::time::timeout(Duration::from_millis(500), socket.next())
            .await
            .ok()
            .flatten()
            .and_then(Result::ok);
        match message {
            Some(Message::Text(text)) => {
                let value: serde_json::Value = serde_json::from_str(&text).unwrap();
                match value["type"].as_str() {
                    Some("transcript") => {
                        assert_eq!(value["stream_id"], 0);
                        assert_eq!(value["channel_index"], 0);
                        saw_transcript = true;
                    }
                    Some("wake_detected") => saw_wake = true,
                    Some("assistant_text") => {
                        assert_eq!(value["text"], "Hello back");
                        saw_assistant = true;
                    }
                    _ => {}
                }
            }
            Some(Message::Binary(bytes)) => {
                assert_eq!(&bytes[..], b"spoken");
                saw_audio = true;
            }
            _ => {}
        }
    }
    assert!(
        saw_transcript && saw_wake && saw_assistant && saw_audio,
        "{saw_transcript} {saw_wake} {saw_assistant} {saw_audio}"
    );
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

fn wav_bytes() -> Vec<u8> {
    let samples = speech_like_samples(8_000);
    encode_pcm16k_wav(&samples)
}

fn speech_like_samples(count: usize) -> Vec<i16> {
    (0..count)
        .map(|index| {
            let t = index as f32 / 16_000.0;
            let env = 0.5 + 0.5 * (2.0 * std::f32::consts::PI * 4.0 * t).sin();
            let f0 = 120.0 + 30.0 * (2.0 * std::f32::consts::PI * 3.0 * t).sin();
            let sig = 0.7 * (2.0 * std::f32::consts::PI * f0 * t).sin()
                + 0.3 * (2.0 * std::f32::consts::PI * 2.0 * f0 * t).sin()
                + 0.2 * (2.0 * std::f32::consts::PI * 3.0 * f0 * t).sin();
            ((sig * env * 0.6).clamp(-1.0, 1.0) * 32_767.0) as i16
        })
        .collect()
}

fn encode_pcm16k_wav(samples: &[i16]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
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
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}
