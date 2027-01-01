use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{
    CorrectionKind, DraftMode, RecordingSource, Transcript, TranscriptStatus, Utterance, Word,
};
use sap_processing::{AudioInput, TranscribeError, TranscribePolicy, Transcriber, pcm16k_to_wav};
use sap_server::correction::CorrectionHandler;
use sap_store::Store;
use serde_json::json;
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

fn utterance(id: Uuid, start_ms: u64, end_ms: u64, words: &[(&str, &str)]) -> Utterance {
    let step = if words.is_empty() {
        0
    } else {
        (end_ms - start_ms) / words.len() as u64
    };
    Utterance {
        id,
        start_ms,
        end_ms,
        text: words
            .iter()
            .map(|(_, text)| *text)
            .collect::<Vec<_>>()
            .join(" "),
        speaker: None,
        words: words
            .iter()
            .enumerate()
            .map(|(index, (id, text))| Word {
                id: Uuid::parse_str(id).unwrap_or_else(|_| Uuid::new_v4()),
                start_ms: start_ms + index as u64 * step,
                end_ms: start_ms + (index as u64 + 1) * step,
                text: (*text).to_owned(),
                confidence: Some(0.9),
                estimated: false,
            })
            .collect(),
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
    }
}

fn turn_policy(turn_count: u32) -> serde_json::Value {
    json!({"rolling_correction": {"enabled": true, "mode": "turn_count", "turn_count": turn_count}})
}

fn window_policy(seconds: u64) -> serde_json::Value {
    json!({"rolling_correction": {"enabled": true, "mode": "window_lifetime", "window_lifetime_seconds": seconds}})
}

async fn create_session(store: &Store, policy: serde_json::Value) -> sap_domain::SessionId {
    let session = store
        .create_session(
            sap_server::auth::LOCAL_OWNER,
            "local",
            DraftMode::Server,
            "audio/wav",
            policy,
        )
        .await
        .unwrap();
    store
        .create_recording(
            sap_server::auth::LOCAL_OWNER,
            session,
            RecordingSource::Live,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    session
}

#[tokio::test]
async fn turn_count_accumulates_whole_turns_and_emits_windows() {
    let (_guard, store, _db_lock) = test_store().await;
    let session = create_session(&store, turn_policy(5)).await;

    let words = [(Uuid::new_v4().to_string(), "hello")];
    let turns: Vec<Utterance> = (0..10)
        .map(|index| {
            utterance(
                Uuid::new_v4(),
                index * 1000,
                index * 1000 + 900,
                &[(words[0].0.as_str(), words[0].1)],
            )
        })
        .collect();
    for turn in &turns[..4] {
        assert!(
            store
                .record_live_turns(
                    sap_server::auth::LOCAL_OWNER,
                    session,
                    std::slice::from_ref(turn)
                )
                .await
                .unwrap()
                .is_empty()
        );
    }
    let windows = store
        .record_live_turns(sap_server::auth::LOCAL_OWNER, session, &[turns[4].clone()])
        .await
        .unwrap();
    assert_eq!(windows.len(), 1);
    // Duplicate utterance IDs are ignored.
    assert!(
        store
            .record_live_turns(sap_server::auth::LOCAL_OWNER, session, &[turns[4].clone()])
            .await
            .unwrap()
            .is_empty()
    );
    let rest = store
        .record_live_turns(sap_server::auth::LOCAL_OWNER, session, &turns[5..])
        .await
        .unwrap();
    assert_eq!(rest.len(), 1);

    let claimed = store
        .claim_correction_window("test", Duration::from_secs(10))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.start_ms, 0);
    assert_eq!(claimed.end_ms, 4_900);
    assert_eq!(
        claimed.utterance_ids,
        turns[..5].iter().map(|u| u.id).collect::<Vec<_>>()
    );
    assert_eq!(claimed.fast_utterances.len(), 5);
}

#[tokio::test]
async fn window_lifetime_waits_for_turn_boundaries_and_long_turn() {
    let (_guard, store, _db_lock) = test_store().await;
    let session = create_session(&store, window_policy(15)).await;
    let word_id = Uuid::new_v4().to_string();
    let make = |start, end| utterance(Uuid::new_v4(), start, end, &[(word_id.as_str(), "hello")]);
    assert!(
        store
            .record_live_turns(
                sap_server::auth::LOCAL_OWNER,
                session,
                &[make(0, 5_000), make(5_000, 10_000), make(10_000, 14_000)],
            )
            .await
            .unwrap()
            .is_empty()
    );
    let windows = store
        .record_live_turns(
            sap_server::auth::LOCAL_OWNER,
            session,
            &[make(14_000, 15_000)],
        )
        .await
        .unwrap();
    assert_eq!(windows.len(), 1);
    let window = store
        .claim_correction_window("test", Duration::from_secs(10))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(window.start_ms, 0);
    assert_eq!(window.end_ms, 15_000);
    assert_eq!(window.utterance_ids.len(), 4);
    store
        .complete_correction_window(window.id, "test", None)
        .await
        .unwrap();

    // A single long turn fires only at its own end and covers the whole turn.
    let long_turn = make(15_000, 40_000);
    let windows = store
        .record_live_turns(
            sap_server::auth::LOCAL_OWNER,
            session,
            std::slice::from_ref(&long_turn),
        )
        .await
        .unwrap();
    assert_eq!(windows.len(), 1);
    let claimed = store
        .claim_correction_window("test", Duration::from_secs(10))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.start_ms, 15_000);
    assert_eq!(claimed.end_ms, 40_000);
    assert_eq!(claimed.utterance_ids, vec![long_turn.id]);
}

#[tokio::test]
async fn disabled_sessions_do_not_queue_windows() {
    let (_guard, store, _db_lock) = test_store().await;
    let session = create_session(&store, json!({"rolling_correction": {"enabled": false}})).await;
    let word_id = Uuid::new_v4().to_string();
    let turns: Vec<Utterance> = (0..10)
        .map(|index| {
            utterance(
                Uuid::new_v4(),
                index * 1000,
                index * 1000 + 900,
                &[(word_id.as_str(), "hello")],
            )
        })
        .collect();
    assert!(
        store
            .record_live_turns(sap_server::auth::LOCAL_OWNER, session, &turns)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .claim_correction_window("test", Duration::from_secs(10))
            .await
            .unwrap()
            .is_none()
    );
}

struct FixedCorrector {
    text: &'static str,
    calls: Arc<AtomicUsize>,
    delay: Duration,
}

#[async_trait]
impl Transcriber for FixedCorrector {
    async fn transcribe(
        &self,
        _audio: AudioInput<'_>,
        _policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        let words: Vec<Word> = self
            .text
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
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            language_evidence: None,
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            utterances: vec![Utterance {
                id: Uuid::new_v4(),
                start_ms: 0,
                end_ms: words.len() as u64 * 100,
                text: self.text.to_owned(),
                speaker: None,
                words,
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

async fn setup_window_with_audio(
    store: &Store,
    root: &std::path::Path,
    turns: &[Utterance],
    policy: serde_json::Value,
) -> CorrectionHandler {
    let local = Arc::new(LocalAudioStore::new(root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local.clone() as Arc<dyn AudioStore>)]);
    let _registry = AudioStoreRegistry::new("local", stores.clone()).unwrap();
    let session = create_session(store, policy).await;
    // Store each turn as its own WAV chunk with matching duration.
    for (index, turn) in turns.iter().enumerate() {
        let samples = vec![0_i16; usize::try_from(turn.end_ms - turn.start_ms).unwrap() * 16];
        let wav = pcm16k_to_wav(&samples).unwrap();
        let key = format!("sessions/{session}/chunks/0/0/{index:020}");
        let mut reader: &[u8] = &wav;
        local.put(&key, &mut reader).await.unwrap();
        store
            .add_session_chunk(
                sap_server::auth::LOCAL_OWNER,
                session,
                0,
                0,
                index as u64,
                &key,
                wav.len() as i64,
            )
            .await
            .unwrap();
    }
    let windows = store
        .record_live_turns(sap_server::auth::LOCAL_OWNER, session, turns)
        .await
        .unwrap();
    assert_eq!(windows.len(), 1);
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let registry = AudioStoreRegistry::new("local", stores).unwrap();
    CorrectionHandler {
        store: store.clone(),
        audio_stores: registry,
        filter_invented_text: true,
        transcriber: Arc::new(FixedCorrector {
            text: "hello world hello world hello world hello world hello world",
            calls: Arc::new(AtomicUsize::new(0)),
            delay: Duration::ZERO,
        }),
    }
}

#[tokio::test]
async fn worker_diffs_against_fast_words_and_persists_correction_event() {
    let (_guard, store, _db_lock) = test_store().await;
    let root = std::env::temp_dir().join(format!("sap-correction-test-{}", Uuid::new_v4()));
    let word1 = Uuid::new_v4();
    let word2 = Uuid::new_v4();
    let turn = utterance(
        Uuid::new_v4(),
        0,
        1_000,
        &[
            (word1.to_string().as_str(), "helo"),
            (word2.to_string().as_str(), "world"),
        ],
    );
    let turns: Vec<Utterance> = (0..5)
        .map(|index| {
            let mut turn = turn.clone();
            turn.id = Uuid::new_v4();
            turn.start_ms = index * 1_000;
            turn.end_ms = index * 1_000 + 1_000;
            turn.words[0].start_ms = turn.start_ms;
            turn.words[0].end_ms = turn.start_ms + 500;
            turn.words[1].start_ms = turn.start_ms + 500;
            turn.words[1].end_ms = turn.end_ms;
            turn
        })
        .collect();
    let handler = setup_window_with_audio(&store, &root, &turns, turn_policy(5)).await;
    let claimed = store
        .claim_correction_window("inspect", Duration::from_secs(1))
        .await
        .unwrap()
        .unwrap();
    // Complete the probe claim by making it expired for the real handler.
    sqlx::query("UPDATE correction_windows SET status = 'pending', lease_owner = NULL, lease_expires_at = NULL, attempts = 0 WHERE id = $1")
        .bind(claimed.id)
        .execute(store.pool())
        .await
        .unwrap();

    assert!(
        handler
            .process_next("worker", Duration::from_secs(10))
            .await
            .unwrap()
    );
    let events = store
        .list_recording_events(
            sap_server::auth::LOCAL_OWNER,
            store
                .get_recording_by_session(sap_server::auth::LOCAL_OWNER, claimed.session_id)
                .await
                .unwrap()
                .unwrap()
                .id,
            0,
            100,
        )
        .await
        .unwrap();
    let correction = events
        .iter()
        .find(|event| event.event_type == "correction")
        .expect("correction event");
    let spans = correction.payload["spans"].as_array().unwrap();
    assert!(!spans.is_empty());
    assert_eq!(spans[0]["utterance_id"], turns[0].id.to_string());
    assert_eq!(spans[0]["from_word_id"], word1.to_string());
    assert_eq!(spans[0]["kind"], "replace");
    assert_eq!(spans[0]["text"], "hello");

    // The event is durable and replayable after a cursor for reconnects.
    let replay = store
        .list_recording_events(
            sap_server::auth::LOCAL_OWNER,
            store
                .get_recording_by_session(sap_server::auth::LOCAL_OWNER, claimed.session_id)
                .await
                .unwrap()
                .unwrap()
                .id,
            correction.id,
            100,
        )
        .await
        .unwrap();
    assert!(replay.iter().all(|event| event.id > correction.id));
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn late_correction_never_replaces_final_transcript() {
    let (_guard, store, _db_lock) = test_store().await;
    let root = std::env::temp_dir().join(format!("sap-correction-final-{}", Uuid::new_v4()));
    let word = Uuid::new_v4().to_string();
    let turns: Vec<Utterance> = (0..5)
        .map(|index| {
            utterance(
                Uuid::new_v4(),
                index * 1000,
                index * 1000 + 900,
                &[(word.as_str(), "helo")],
            )
        })
        .collect();
    let handler = setup_window_with_audio(&store, &root, &turns, turn_policy(5)).await;
    let claimed = store
        .claim_correction_window("inspect", Duration::from_secs(1))
        .await
        .unwrap()
        .unwrap();
    sqlx::query("UPDATE correction_windows SET status = 'pending', lease_owner = NULL, lease_expires_at = NULL, attempts = 0 WHERE id = $1")
        .bind(claimed.id)
        .execute(store.pool())
        .await
        .unwrap();
    let final_transcript = Transcript {
        invented_text_removed: Default::default(),
        skipped_audio_ms: 0,
        speech_disagreements: Vec::new(),
        second_check_model_ms: None,
        language_evidence: None,
        status: TranscriptStatus::Final,
        language: Some("en".into()),
        utterances: vec![utterance(
            Uuid::new_v4(),
            0,
            4_500,
            &[(word.as_str(), "hello")],
        )],
        model_provenance: Vec::new(),
        skipped_speaker_ids: Vec::new(),
        warnings: Vec::new(),
        languages: Vec::new(),
    };
    let content = serde_json::to_value(&final_transcript).unwrap();
    sqlx::query(
        "INSERT INTO transcripts (id, session_id, status, content, tenant_id, app_id) \
         VALUES ($1, $2, 'final', $3, $4, $5)",
    )
    .bind(Uuid::new_v4())
    .bind(claimed.session_id.0)
    .bind(content)
    .bind(sap_server::auth::LOCAL_TENANT_ID.0)
    .bind(sap_server::auth::LOCAL_APP_ID.0)
    .execute(store.pool())
    .await
    .unwrap();

    assert!(
        handler
            .process_next("worker", Duration::from_secs(10))
            .await
            .unwrap()
    );
    let status: String = sqlx::query_scalar("SELECT status FROM correction_windows WHERE id = $1")
        .bind(claimed.id)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(status, "skipped");
    let corrections: i64 =
        sqlx::query_scalar("SELECT count(*) FROM recording_events WHERE event_type = 'correction'")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(corrections, 0);
    let final_status: String =
        sqlx::query_scalar("SELECT status FROM transcripts WHERE session_id = $1")
            .bind(claimed.session_id.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(final_status, "final");
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn duplicate_claim_and_stale_lease_are_rejected() {
    let (_guard, store, _db_lock) = test_store().await;
    let root = std::env::temp_dir().join(format!("sap-correction-claim-{}", Uuid::new_v4()));
    let word = Uuid::new_v4().to_string();
    let turns: Vec<Utterance> = (0..5)
        .map(|index| {
            utterance(
                Uuid::new_v4(),
                index * 1000,
                index * 1000 + 900,
                &[(word.as_str(), "helo")],
            )
        })
        .collect();
    let _handler = setup_window_with_audio(&store, &root, &turns, turn_policy(5)).await;
    let first = store
        .claim_correction_window("worker-a", Duration::from_millis(50))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.attempts, 1);
    // While leased, another worker cannot claim the same window.
    assert!(
        store
            .claim_correction_window("worker-b", Duration::from_secs(10))
            .await
            .unwrap()
            .is_none()
    );
    // Expire the first lease and let worker-b claim it once.
    sqlx::query(
        "UPDATE correction_windows SET lease_expires_at = now() - interval '1 second' WHERE id = $1",
    )
    .bind(first.id)
    .execute(store.pool())
    .await
    .unwrap();
    let second = store
        .claim_correction_window("worker-b", Duration::from_secs(10))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second.id, first.id);
    assert_eq!(second.attempts, 2);
    let event = sap_domain::CorrectionEvent {
        window_id: second.id,
        session_id: second.session_id,
        window: sap_domain::CorrectionRange {
            start_ms: second.start_ms,
            end_ms: second.end_ms,
        },
        spans: vec![sap_domain::CorrectionSpan {
            utterance_id: turns[0].id,
            from_word_id: Some(turns[0].words[0].id),
            to_word_id: Some(turns[0].words[0].id),
            from_word_index: 0,
            to_word_index: 1,
            from_ms: 0,
            to_ms: 900,
            old_text: "helo".into(),
            text: "hello".into(),
            kind: CorrectionKind::Replace,
        }],
    };
    // Stale lease owner cannot complete after claim moved on.
    assert!(
        !store
            .complete_correction_window(first.id, "worker-a", Some(&event))
            .await
            .unwrap()
    );
    assert!(
        store
            .complete_correction_window(second.id, "worker-b", Some(&event))
            .await
            .unwrap()
    );
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn session_api_validates_and_exposes_rolling_correction() {
    let (_guard, store, _db_lock) = test_store().await;
    let auth = sap_server::auth::AuthService::for_local_tests(store.clone())
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("sap-rolling-api-{}", Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let app = sap_server::api::router(sap_server::api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        cluster: None,
        shutdown: Default::default(),
        store: store.clone(),
        auth,
        audio_stores: AudioStoreRegistry::new("local", stores).unwrap(),
        speaker_sources: Default::default(),
        embedder: None,
        live_transcriber: None,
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
    let client = reqwest::Client::new();
    let invalid = client
        .post(format!("http://{address}/v1/sessions"))
        .json(&json!({
            "rolling_correction": {
                "enabled": true,
                "mode": "turn_count",
                "turn_count": 4
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), reqwest::StatusCode::BAD_REQUEST);
    let invalid_mode = client
        .post(format!("http://{address}/v1/sessions"))
        .json(&json!({
            "rolling_correction": {
                "enabled": true,
                "mode": "window_lifetime",
                "window_lifetime_seconds": 901
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid_mode.status(), reqwest::StatusCode::BAD_REQUEST);
    let created: serde_json::Value = client
        .post(format!("http://{address}/v1/sessions"))
        .json(&json!({
            "rolling_correction": {
                "enabled": true,
                "mode": "window_lifetime"
            }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let session_id = created["id"].as_str().unwrap();
    let session: serde_json::Value = client
        .get(format!("http://{address}/v1/sessions/{session_id}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        session["rolling_correction"],
        json!({"enabled": true, "mode": "window_lifetime", "window_lifetime_seconds": 30})
    );
    // Recording creation accepts the same top-level option.
    let recording: serde_json::Value = client
        .post(format!("http://{address}/v1/recordings"))
        .json(&json!({
            "source": "live",
            "rolling_correction": {
                "enabled": true,
                "mode": "turn_count",
                "turn_count": 10
            }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        recording["policy"]["rolling_correction"],
        json!({"enabled": true, "mode": "turn_count", "turn_count": 10})
    );
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}
