use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{DraftMode, RecordingId, RecordingSource, SessionId, SessionStatus};
use sap_server::api;
use sap_server::auth::{AuthService, LOCAL_OWNER};
use sap_store::Store;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
async fn upload_recording_resumes_checks_checksums_and_deletes() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let auth = sap_server::auth::AuthService::for_local_tests(store.clone())
        .await
        .unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424243)")
        .execute(&mut *db_lock)
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("sap-recording-test-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local.clone() as Arc<dyn AudioStore>)]);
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
    let wav = wav_bytes();
    let checksum = sap_server::upload::sha256_hex(&wav);

    let created: Value = client
        .post(format!("http://{address}/v1/recordings"))
        .json(&json!({
            "source": "upload",
            "media_type": "audio/wav",
            "expected_size_bytes": wav.len(),
            "checksum_sha256": checksum,
            "title": "sample.wav"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["status"], "uploading");

    let (mut socket, _) =
        tokio_tungstenite::connect_async(format!("ws://{address}/v1/recordings/{id}/stream"))
            .await
            .unwrap();
    assert_eq!(next_json(&mut socket).await["type"], "snapshot");
    let frame = sap_server::upload::encode_chunk(0, 0, 0, &wav);
    socket.send(Message::binary(frame.clone())).await.unwrap();
    let ack = next_json(&mut socket).await;
    assert_eq!(ack["type"], "chunk_ack");
    assert_eq!(ack["watermark"], 1);
    socket.send(Message::binary(frame.clone())).await.unwrap();
    assert_eq!(next_json(&mut socket).await["watermark"], 1);

    let conflict = sap_server::upload::encode_chunk(0, 0, 0, b"different");
    socket.send(Message::binary(conflict)).await.unwrap();
    let error = next_json(&mut socket).await;
    assert_eq!(error["type"], "error");
    assert_eq!(error["code"], "sequence_conflict");

    let gap = sap_server::upload::encode_chunk(0, 0, 2, b"gap");
    socket.send(Message::binary(gap)).await.unwrap();
    assert_eq!(next_json(&mut socket).await["code"], "sequence_gap");

    let feedback: Value = client
        .get(format!("http://{address}/v1/recordings/{id}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(feedback["uploaded_bytes"], wav.len());

    let finalized = client
        .post(format!("http://{address}/v1/recordings/{id}/finalize"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert!(finalized.status().is_success());

    let list: Value = client
        .get(format!("http://{address}/v1/recordings"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["items"][0]["id"], id);

    let deleted = client
        .delete(format!("http://{address}/v1/recordings/{id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), reqwest::StatusCode::NO_CONTENT);
    let gone = client
        .get(format!("http://{address}/v1/recordings/{id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(gone.status(), reqwest::StatusCode::NOT_FOUND);

    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn concurrent_chunk_write_keeps_winner_blob_and_cleans_loser() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424243)")
        .execute(&mut *db_lock)
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("sap-chunk-race-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local.clone() as Arc<dyn AudioStore>)]);
    let auth = AuthService::for_local_tests(store.clone()).await.unwrap();
    let state = api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        cluster: None,
        shutdown: Default::default(),
        store: store.clone(),
        auth: auth.clone(),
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
    };
    let session = store
        .create_session(
            LOCAL_OWNER,
            "local",
            DraftMode::Server,
            "audio/wav",
            json!({}),
        )
        .await
        .unwrap();
    let recording = store
        .create_recording(
            LOCAL_OWNER,
            session,
            RecordingSource::Upload,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let payload_a = b"alpha payload".to_vec();
    let payload_b = b"bravo payload".to_vec();
    let frame_a = sap_server::upload::encode_chunk(0, 0, 0, &payload_a);
    let frame_b = sap_server::upload::encode_chunk(0, 0, 0, &payload_b);
    let state_a = state.clone();
    let state_b = state.clone();
    let task_a = tokio::spawn(async move {
        let parsed = sap_server::upload::parse_chunk(&frame_a).unwrap();
        sap_server::upload::store_chunk(&state_a, LOCAL_OWNER, None, session, &parsed).await
    });
    let task_b = tokio::spawn(async move {
        let parsed = sap_server::upload::parse_chunk(&frame_b).unwrap();
        sap_server::upload::store_chunk(&state_b, LOCAL_OWNER, None, session, &parsed).await
    });
    let result_a = task_a.await.unwrap();
    let result_b = task_b.await.unwrap();
    assert_ne!(
        result_a.is_ok(),
        result_b.is_ok(),
        "{result_a:?} {result_b:?}"
    );
    let conflict = result_a.as_ref().err().or(result_b.as_ref().err()).unwrap();
    assert_eq!(conflict.code, "sequence_conflict");

    let chunks = store
        .list_session_chunks(LOCAL_OWNER, session)
        .await
        .unwrap();
    assert_eq!(chunks.len(), 1);
    let mut reader = local.get(&chunks[0].object_key).await.unwrap();
    let mut bytes = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut reader, &mut bytes)
        .await
        .unwrap();
    assert_eq!(
        Some(sap_server::upload::sha256_hex(&bytes)),
        chunks[0].checksum_sha256
    );
    let entries: Vec<_> = std::fs::read_dir(
        root.join("sessions")
            .join(session.to_string())
            .join("chunks/0/0"),
    )
    .unwrap()
    .collect();
    assert_eq!(entries.len(), 1, "losing chunk blob should be deleted");
    store
        .delete_recording(LOCAL_OWNER, recording)
        .await
        .unwrap();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn finalize_locks_session_against_racing_chunk() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424243)")
        .execute(&mut *db_lock)
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("sap-finalize-race-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local.clone() as Arc<dyn AudioStore>)]);
    let auth = AuthService::for_local_tests(store.clone()).await.unwrap();
    let state = api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        cluster: None,
        shutdown: Default::default(),
        store: store.clone(),
        auth: auth.clone(),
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
    };
    let session = store
        .create_session(
            LOCAL_OWNER,
            "local",
            DraftMode::Server,
            "audio/wav",
            json!({}),
        )
        .await
        .unwrap();
    let recording = store
        .create_recording(
            LOCAL_OWNER,
            session,
            RecordingSource::Upload,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let frame0 = sap_server::upload::encode_chunk(0, 0, 0, b"first");
    let parsed0 = sap_server::upload::parse_chunk(&frame0).unwrap();
    sap_server::upload::store_chunk(&state, LOCAL_OWNER, None, session, &parsed0)
        .await
        .unwrap();

    let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let finalize_store = store.clone();
    let finalize_task = tokio::spawn(async move {
        finalize_store
            .finalize_session_with::<_, _, sap_store::StoreError>(
                LOCAL_OWNER,
                session,
                move |_chunks| async move {
                    let _ = started_tx.send(());
                    let _ = release_rx.await;
                    Ok(None)
                },
            )
            .await
    });
    started_rx.await.unwrap();
    let chunk_state = state.clone();
    let chunk_task = tokio::spawn(async move {
        let frame = sap_server::upload::encode_chunk(0, 0, 1, b"late");
        let parsed = sap_server::upload::parse_chunk(&frame).unwrap();
        sap_server::upload::store_chunk(&chunk_state, LOCAL_OWNER, None, session, &parsed).await
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !chunk_task.is_finished(),
        "racing chunk should wait for lock"
    );
    let _ = release_tx.send(());
    let jobs = finalize_task.await.unwrap().unwrap();
    assert_eq!(jobs.len(), 1);
    let late = chunk_task.await.unwrap();
    let error = late.expect_err("late chunk must be rejected");
    assert!(error.fatal);
    assert_eq!(error.code, "closed");
    assert_eq!(
        store
            .list_session_chunks(LOCAL_OWNER, session)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .get_session(LOCAL_OWNER, session)
            .await
            .unwrap()
            .unwrap()
            .status,
        SessionStatus::Closed
    );
    let entries: Vec<_> = std::fs::read_dir(
        root.join("sessions")
            .join(session.to_string())
            .join("chunks/0/0"),
    )
    .unwrap()
    .collect();
    assert_eq!(entries.len(), 1, "rejected chunk blob should be removed");
    store
        .delete_recording(LOCAL_OWNER, recording)
        .await
        .unwrap();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn recording_finalize_retry_revisions_and_internal_error_mapping() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424243)")
        .execute(&mut *db_lock)
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("sap-recordings-http-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local.clone() as Arc<dyn AudioStore>)]);
    let auth = AuthService::for_local_tests(store.clone()).await.unwrap();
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
    let bytes = b"audio bytes".to_vec();
    let checksum = sap_server::upload::sha256_hex(&bytes);
    let created: Value = client
        .post(format!("http://{address}/v1/recordings"))
        .json(&json!({
            "source": "upload",
            "media_type": "audio/wav",
            "expected_size_bytes": bytes.len(),
            "checksum_sha256": checksum,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = created["id"].as_str().unwrap().to_owned();
    let session_id = SessionId(
        created["session_id"]
            .as_str()
            .unwrap()
            .parse::<uuid::Uuid>()
            .unwrap(),
    );

    let retry_open = client
        .post(format!(
            "http://{address}/v1/recordings/{id}/transcriptions"
        ))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(retry_open.status(), reqwest::StatusCode::CONFLICT);

    let frame = sap_server::upload::encode_chunk(0, 0, 0, &bytes);
    let uploaded = client
        .post(format!("http://{address}/v1/recordings/{id}/chunks"))
        .body(frame)
        .send()
        .await
        .unwrap();
    assert!(uploaded.status().is_success());
    let bad_finalize = client
        .post(format!("http://{address}/v1/recordings/{id}/finalize"))
        .json(&json!({"checksum_sha256": "0".repeat(64)}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_finalize.status(), reqwest::StatusCode::BAD_REQUEST);
    let still_open: Value = client
        .get(format!("http://{address}/v1/recordings/{id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(still_open["status"], "uploading");

    let finalized = client
        .post(format!("http://{address}/v1/recordings/{id}/finalize"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert!(finalized.status().is_success());
    let retry_active = client
        .post(format!(
            "http://{address}/v1/recordings/{id}/transcriptions"
        ))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(retry_active.status(), reqwest::StatusCode::CONFLICT);

    let job_id: uuid::Uuid =
        sqlx::query_scalar("SELECT job_id FROM session_jobs WHERE session_id = $1 LIMIT 1")
            .bind(session_id.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
    let transcript = json!({
        "status": "final",
        "language": "en",
        "utterances": [{
            "id": uuid::Uuid::new_v4(),
            "start_ms": 0,
            "end_ms": 100,
            "text": "hello",
            "speaker": null,
            "words": []
        }]
    });
    sqlx::query(
        "INSERT INTO transcripts \
         (id, job_id, session_id, status, content, stream_id, channel_index, tenant_id, app_id) \
         VALUES ($1, $2, $3, 'final', $4, 0, 0, $5, $6)",
    )
    .bind(uuid::Uuid::new_v4())
    .bind(job_id)
    .bind(session_id.0)
    .bind(&transcript)
    .bind(LOCAL_OWNER.tenant_id.0)
    .bind(LOCAL_OWNER.app_id.0)
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query("UPDATE jobs SET status = 'succeeded' WHERE id = $1")
        .bind(job_id)
        .execute(store.pool())
        .await
        .unwrap();
    let snapshot: Value = client
        .get(format!("http://{address}/v1/recordings/{id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snapshot["status"], "ready");
    assert_eq!(snapshot["parts"][0]["revision"], 1);
    assert_eq!(
        snapshot["parts"][0]["transcript"]["model_provenance"],
        json!([])
    );
    let transcript_response: Value = client
        .get(format!("http://{address}/v1/recordings/{id}/transcript"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        transcript_response["parts"][0]["transcript"]["model_provenance"],
        json!([])
    );
    let revisions: Value = client
        .get(format!(
            "http://{address}/v1/recordings/{id}/transcript/revisions"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(revisions["revisions"].as_array().unwrap().len(), 1);
    assert_eq!(revisions["revisions"][0]["revision"], 1);
    assert_eq!(
        revisions["revisions"][0]["transcript"]["model_provenance"],
        json!([])
    );

    // A missing stored chunk is an internal failure, not a 400 validation error.
    let created_internal: Value = client
        .post(format!("http://{address}/v1/recordings"))
        .json(&json!({
            "source": "upload",
            "media_type": "audio/wav",
            "expected_size_bytes": bytes.len(),
            "checksum_sha256": checksum,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let internal_id = created_internal["id"].as_str().unwrap().to_owned();
    let internal_session = SessionId(
        created_internal["session_id"]
            .as_str()
            .unwrap()
            .parse::<uuid::Uuid>()
            .unwrap(),
    );
    let frame = sap_server::upload::encode_chunk(0, 0, 0, &bytes);
    client
        .post(format!(
            "http://{address}/v1/recordings/{internal_id}/chunks"
        ))
        .body(frame)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let chunk = store
        .list_session_chunks(LOCAL_OWNER, internal_session)
        .await
        .unwrap()
        .remove(0);
    local.delete(&chunk.object_key).await.unwrap();
    let internal = client
        .post(format!(
            "http://{address}/v1/recordings/{internal_id}/finalize"
        ))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        internal.status(),
        reqwest::StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(
        store
            .get_session(LOCAL_OWNER, internal_session)
            .await
            .unwrap()
            .unwrap()
            .status,
        SessionStatus::Open
    );
    client
        .delete(format!("http://{address}/v1/recordings/{id}"))
        .send()
        .await
        .unwrap();
    client
        .delete(format!("http://{address}/v1/recordings/{internal_id}"))
        .send()
        .await
        .unwrap();
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn audio_upload_publishes_linked_recording_and_job() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424243)")
        .execute(&mut *db_lock)
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("sap-audio-link-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let auth = AuthService::for_local_tests(store.clone()).await.unwrap();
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
    let wav = wav_bytes();
    let uploaded: Value = client
        .post(format!("http://{address}/v1/audio"))
        .header("Content-Type", "audio/wav")
        .body(wav.clone())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let audio_id = uploaded["id"].as_str().unwrap().to_owned();
    let recording_id = uploaded["recording_id"].as_str().unwrap().to_owned();
    let recording: Value = client
        .get(format!("http://{address}/v1/recordings/{recording_id}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recording["source"], "upload");
    assert_eq!(recording["expected_size_bytes"], wav.len());
    let job: Value = client
        .post(format!("http://{address}/v1/jobs"))
        .json(&json!({"audio_id": audio_id, "policy": {"language": "en"}}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let job_id = job["id"].as_str().unwrap();
    let linked: Value = client
        .get(format!("http://{address}/v1/recordings/{recording_id}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(linked["status"], "processing");
    assert_eq!(linked["parts"][0]["job_id"], job_id);
    assert_eq!(linked["parts"][0]["audio_id"], audio_id);
    client
        .delete(format!("http://{address}/v1/recordings/{recording_id}"))
        .send()
        .await
        .unwrap();
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn recording_stream_streams_new_durable_events_after_connect() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424243)")
        .execute(&mut *db_lock)
        .await
        .unwrap();
    let root = std::env::temp_dir().join(format!("sap-event-stream-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let auth = AuthService::for_local_tests(store.clone()).await.unwrap();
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
    let created: Value = client
        .post(format!("http://{address}/v1/recordings"))
        .json(&json!({"source": "live"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = created["id"].as_str().unwrap().to_owned();
    let (mut socket, _) =
        tokio_tungstenite::connect_async(format!("ws://{address}/v1/recordings/{id}/stream"))
            .await
            .unwrap();
    assert_eq!(next_json(&mut socket).await["type"], "snapshot");
    store
        .append_recording_event(
            LOCAL_OWNER,
            RecordingId(id.parse::<uuid::Uuid>().unwrap()),
            "status",
            &json!({"status": "processing"}),
        )
        .await
        .unwrap();
    let event = next_json(&mut socket).await;
    assert_eq!(event["type"], "event");
    assert_eq!(event["event_type"], "status");
    assert_eq!(event["data"]["status"], "processing");
    client
        .delete(format!("http://{address}/v1/recordings/{id}"))
        .send()
        .await
        .unwrap();
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

async fn next_json(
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
