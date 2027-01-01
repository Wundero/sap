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

struct FixedLiveTranscriber {
    text: &'static str,
}

#[async_trait]
impl Transcriber for FixedLiveTranscriber {
    async fn transcribe(
        &self,
        _audio: AudioInput<'_>,
        _policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        Ok(Transcript {
            language_evidence: None,
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            utterances: vec![Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms: 100,
                text: self.text.into(),
                speaker: None,
                words: Vec::new(),
                agreement_score: None,
                confidence_score: None,
                flag_reasons: Vec::new(),
                flagged_for_review: false,
                contested_spans: Vec::new(),
                keyterms: Vec::new(),
                language: None,
                language_confidence: None,
                language_source: None,
                echo: None,
            }],
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            languages: Vec::new(),
        })
    }

    fn models(&self) -> Vec<ModelInfo> {
        vec![ModelInfo::new("fixed-live", "1")]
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

struct WindowEvidenceTranscriber {
    policies: Arc<std::sync::Mutex<Vec<TranscribePolicy>>>,
    calls: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl Transcriber for WindowEvidenceTranscriber {
    async fn transcribe(
        &self,
        _audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        self.policies.lock().unwrap().push(policy.clone());
        let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let (mass, low_score) = if call == 1 {
            (0.75, false)
        } else {
            (0.25, true)
        };
        Ok(Transcript {
            language_evidence: Some(sap_domain::LanguageEvidence {
                allowed_mass: Some(mass),
                fallback_used: false,
                low_score,
            }),
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            languages: Vec::new(),
            utterances: vec![Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms: 500,
                text: format!("window {call}"),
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

    fn models(&self) -> Vec<ModelInfo> {
        vec![ModelInfo::new("fake-window", "1")]
    }
}

async fn create_session_with_policy(
    store: &Store,
    policy: serde_json::Value,
) -> sap_domain::SessionId {
    store
        .create_session(
            sap_server::auth::LOCAL_OWNER,
            "local",
            DraftMode::Server,
            "audio/webm",
            policy,
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn live_multi_window_keeps_expected_languages_and_merges_evidence() {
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
    let root = std::env::temp_dir().join(format!("sap-live-expected-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local.clone() as Arc<dyn AudioStore>)]);
    let session = create_session_with_policy(
        &store,
        json!({"expected_languages": ["iw", "EN-us", "es_MX", "he"]}),
    )
    .await;
    let policies = Arc::new(std::sync::Mutex::new(Vec::new()));
    let app = api::router(api::AppState {
        cluster: None,
        shutdown: Default::default(),
        store: store.clone(),
        auth: auth.clone(),
        audio_stores: AudioStoreRegistry::new("local", stores).unwrap(),
        speaker_sources: Default::default(),
        embedder: None,
        live_transcriber: Some(Arc::new(WindowEvidenceTranscriber {
            policies: policies.clone(),
            calls: std::sync::atomic::AtomicUsize::new(0),
        })),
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
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (mut socket, _) =
        tokio_tungstenite::connect_async(format!("ws://{address}/v1/sessions/{session}/stream"))
            .await
            .unwrap();
    let compressed =
        include_bytes!("../../../crates/sap-processing/tests/fixtures/batch_tone.webm");
    let split = compressed.len() / 2;
    socket
        .send(Message::binary(sap_server::upload::encode_chunk(
            0,
            0,
            0,
            &compressed[..split],
        )))
        .await
        .unwrap();
    let mut first = None;
    while first.is_none() {
        let message = next_json(&mut socket).await;
        if message["type"] == "transcript" {
            first = Some(message["transcript"].clone());
        }
    }
    assert_eq!(first.as_ref().unwrap()["utterances"][0]["text"], "window 1");
    assert_eq!(
        first.as_ref().unwrap()["language_evidence"]["allowed_mass"],
        0.75
    );
    assert_eq!(
        first.as_ref().unwrap()["language_evidence"]["low_score"],
        false
    );
    assert_eq!(
        first.as_ref().unwrap()["utterances"][0]["flagged_for_review"],
        false
    );

    tokio::time::sleep(Duration::from_millis(600)).await;
    socket
        .send(Message::binary(sap_server::upload::encode_chunk(
            0,
            0,
            1,
            &compressed[split..],
        )))
        .await
        .unwrap();
    let mut second = None;
    while second.is_none() {
        let message = next_json(&mut socket).await;
        if message["type"] == "transcript" {
            second = Some(message["transcript"].clone());
        }
    }
    assert_eq!(
        second.as_ref().unwrap()["utterances"][1]["text"],
        "window 2"
    );
    assert_eq!(
        second.as_ref().unwrap()["language_evidence"]["allowed_mass"],
        0.25
    );
    assert_eq!(
        second.as_ref().unwrap()["language_evidence"]["low_score"],
        true
    );
    for utterance in second.as_ref().unwrap()["utterances"].as_array().unwrap() {
        assert_eq!(utterance["flagged_for_review"], true, "{utterance}");
    }
    let captured = policies.lock().unwrap().clone();
    assert_eq!(captured.len(), 2);
    for policy in &captured {
        assert_eq!(policy.language, None);
        assert_eq!(
            policy.expected_languages,
            Some(vec!["he".to_owned(), "en".to_owned(), "es".to_owned()])
        );
    }
    let stored = store
        .get_session_provisional_transcript(sap_server::auth::LOCAL_OWNER, session)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        stored
            .language_evidence
            .and_then(|evidence| evidence.allowed_mass),
        Some(0.25)
    );
    assert!(
        stored
            .utterances
            .iter()
            .all(|utterance| utterance.flagged_for_review)
    );
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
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
        filter_invented_text: true,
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
        scheduling: Default::default(),
        audit: Default::default(),
        settings: Default::default(),
        email: None,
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
        filter_invented_text: true,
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
        scheduling: Default::default(),
        audit: Default::default(),
        settings: Default::default(),
        email: None,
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

async fn live_app(
    store: &Store,
    auth: &sap_server::auth::AuthService,
    transcriber: Arc<dyn Transcriber>,
    root: &std::path::Path,
) -> axum::Router {
    let local = Arc::new(LocalAudioStore::new(root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    api::router(api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        cluster: None,
        shutdown: Default::default(),
        store: store.clone(),
        auth: auth.clone(),
        audio_stores: AudioStoreRegistry::new("local", stores).unwrap(),
        speaker_sources: Default::default(),
        embedder: None,
        live_transcriber: Some(transcriber),
        pipeline: None,
        tts: None,
        agent: None,
        acoustic_wake: None,
        models: None,
        compliance: Default::default(),
        audit: Default::default(),
        settings: Default::default(),
        email: None,
        scheduling: Default::default(),
    })
}

#[tokio::test]
async fn live_second_check_transcribes_noisy_speech_and_marks_uncertain() {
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
    let root = std::env::temp_dir().join(format!("sap-live-second-{}", uuid::Uuid::new_v4()));
    let session = store
        .create_session(
            sap_server::auth::LOCAL_OWNER,
            "local",
            DraftMode::Server,
            "audio/wav",
            json!({}),
        )
        .await
        .unwrap();
    let app = live_app(&store, &auth, Arc::new(FakeLiveTranscriber), &root).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (mut socket, _) =
        tokio_tungstenite::connect_async(format!("ws://{address}/v1/sessions/{session}/stream"))
            .await
            .unwrap();
    let frame = sap_server::upload::encode_chunk(0, 0, 0, &noisy_phrase_wav());
    socket.send(Message::binary(frame)).await.unwrap();
    let mut transcript = None;
    while transcript.is_none() {
        let message = next_json(&mut socket).await;
        if message["type"] == "transcript" {
            transcript = Some(message["transcript"].clone());
        }
    }
    let transcript = transcript.unwrap();
    assert_eq!(transcript["utterances"][0]["text"], "live");
    assert_eq!(transcript["utterances"][0]["flagged_for_review"], true);
    assert!(
        transcript["utterances"][0]["flag_reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason == "uncertain_speech_detection")
    );
    assert!(
        !transcript["speech_disagreements"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(transcript["skipped_audio_ms"], 0);
    assert!(transcript.get("second_check_model_ms").is_some());
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn live_second_check_keeps_okay_and_drops_thank_you() {
    for (text, kept) in [("Okay.", true), ("Thank you.", false)] {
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
        let root = std::env::temp_dir().join(format!("sap-live-stock-{}", uuid::Uuid::new_v4()));
        let session = store
            .create_session(
                sap_server::auth::LOCAL_OWNER,
                "local",
                DraftMode::Server,
                "audio/wav",
                json!({}),
            )
            .await
            .unwrap();
        let app = live_app(
            &store,
            &auth,
            Arc::new(FixedLiveTranscriber { text }),
            &root,
        )
        .await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (mut socket, _) = tokio_tungstenite::connect_async(format!(
            "ws://{address}/v1/sessions/{session}/stream"
        ))
        .await
        .unwrap();
        let frame = sap_server::upload::encode_chunk(0, 0, 0, &noisy_phrase_wav());
        socket.send(Message::binary(frame)).await.unwrap();
        let mut transcript = None;
        while transcript.is_none() {
            let message = next_json(&mut socket).await;
            if message["type"] == "transcript" {
                transcript = Some(message["transcript"].clone());
            }
        }
        let transcript = transcript.unwrap();
        if kept {
            assert_eq!(transcript["utterances"][0]["text"], text);
            assert_eq!(transcript["utterances"][0]["flagged_for_review"], true);
            assert_eq!(transcript["skipped_audio_ms"], 0);
        } else {
            assert_eq!(transcript["utterances"].as_array().unwrap().len(), 0);
            assert!(transcript["skipped_audio_ms"].as_u64().unwrap() > 0);
        }
        server.abort();
        let _ = tokio::fs::remove_dir_all(root).await;
        drop(db_lock);
    }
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

fn noise_samples(ms: usize, level_db: f32, seed: &mut u32) -> Vec<i16> {
    let rms = 10_f32.powf(level_db / 20.0);
    let scale = rms * 3_f32.sqrt() * 32_767.0;
    let mut out = Vec::with_capacity(ms * 16);
    for _ in 0..ms * 16 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        let unit = (*seed as f32 / u32::MAX as f32) * 2.0 - 1.0;
        out.push((unit * scale).round() as i16);
    }
    out
}

fn noisy_phrase_wav() -> Vec<u8> {
    let mut seed = 41;
    let mut pcm = noise_samples(600, -35.0, &mut seed);
    pcm.extend(noise_samples(400, -30.0, &mut seed));
    pcm.extend(noise_samples(600, -35.0, &mut seed));
    encode_pcm16k_wav(&pcm)
}

#[tokio::test]
async fn live_second_check_removes_real_sentence_credit_only_with_no_speech_evidence() {
    // Noisy audio only heard by the loudness second check supplies the no-speech evidence.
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
    let root = std::env::temp_dir().join(format!("sap-live-credit-{}", uuid::Uuid::new_v4()));
    let session = store
        .create_session(
            sap_server::auth::LOCAL_OWNER,
            "local",
            DraftMode::Server,
            "audio/wav",
            json!({}),
        )
        .await
        .unwrap();
    let app = live_app(
        &store,
        &auth,
        Arc::new(FixedLiveTranscriber {
            text: "Toplantı yarına kaldı. İzlediğiniz için teşekkür ederim.",
        }),
        &root,
    )
    .await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (mut socket, _) =
        tokio_tungstenite::connect_async(format!("ws://{address}/v1/sessions/{session}/stream"))
            .await
            .unwrap();
    let frame = sap_server::upload::encode_chunk(0, 0, 0, &noisy_phrase_wav());
    socket.send(Message::binary(frame)).await.unwrap();
    let mut transcript = None;
    while transcript.is_none() {
        let message = next_json(&mut socket).await;
        if message["type"] == "transcript" {
            transcript = Some(message["transcript"].clone());
        }
    }
    let transcript = transcript.unwrap();
    assert_eq!(
        transcript["utterances"][0]["text"],
        "Toplantı yarına kaldı."
    );
    assert_eq!(transcript["invented_text_removed"]["subtitle_credit"], 1);
    assert!(
        transcript["utterances"][0]["flag_reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason == "subtitle_credit")
    );
    let parameters: serde_json::Value = sqlx::query_scalar(
        "SELECT parameters FROM model_audit_records WHERE session_id = $1 \
         AND parameters ? 'invented_text_removed' ORDER BY seq DESC LIMIT 1",
    )
    .bind(session.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(parameters["invented_text_removed"]["subtitle_credit"], 1);
    assert_eq!(
        parameters["invented_text_removed"]["reasons"],
        json!(["subtitle_credit"])
    );
    assert!(!parameters.to_string().contains("Toplantı"));
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}
