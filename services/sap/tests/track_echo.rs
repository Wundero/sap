use std::collections::HashMap;
use std::sync::Arc;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::SessionId;
use sap_server::api;
use sap_server::auth::AuthService;
use sap_store::Store;
use serde_json::{Value, json};

async fn test_server() -> (
    sqlx::pool::PoolConnection<sqlx::Postgres>,
    tokio::task::JoinHandle<()>,
    String,
    Store,
    std::path::PathBuf,
) {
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
    let auth = AuthService::for_local_tests(store.clone()).await.unwrap();
    let root = std::env::temp_dir().join(format!("sap-track-echo-api-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let app = api::router(api::AppState {
        speech_second_check: Default::default(),
        filter_invented_text: true,
        cluster: None,
        scheduling: Default::default(),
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
        audit: Default::default(),
        settings: Default::default(),
        email: None,
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (db_lock, server, format!("http://{address}"), store, root)
}

fn relationship() -> Value {
    json!([{
        "local": {"stream_id": 0, "channel_index": 0},
        "remote": {"stream_id": 0, "channel_index": 1}
    }])
}

#[tokio::test]
async fn track_relationships_validate_and_round_trip() {
    let (_lock, server, base, _store, root) = test_server().await;
    let client = reqwest::Client::new();
    let created: Value = client
        .post(format!("{base}/v1/recordings"))
        .json(&json!({
            "source": "upload",
            "expected_size_bytes": 4,
            "track_relationships": relationship(),
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created["track_relationships"], relationship());
    let id = created["id"].as_str().unwrap();
    let session_id = created["session_id"].as_str().unwrap();
    let fetched: Value = client
        .get(format!("{base}/v1/recordings/{id}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fetched["track_relationships"], relationship());
    let session: Value = client
        .get(format!("{base}/v1/sessions/{session_id}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(session["track_relationships"], relationship());

    let session_created: Value = client
        .post(format!("{base}/v1/sessions"))
        .json(&json!({"track_relationships": relationship()}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(session_created["track_relationships"], relationship());
    let session_fetched: Value = client
        .get(format!(
            "{base}/v1/sessions/{}",
            session_created["id"].as_str().unwrap()
        ))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(session_fetched["track_relationships"], relationship());

    for invalid in [
        json!([{
            "local": {"stream_id": 0, "channel_index": 0},
            "remote": {"stream_id": 0, "channel_index": 0}
        }]),
        json!([
            {"local": {"stream_id": 0, "channel_index": 0},
             "remote": {"stream_id": 0, "channel_index": 1}},
            {"local": {"stream_id": 0, "channel_index": 1},
             "remote": {"stream_id": 1, "channel_index": 0}}
        ]),
    ] {
        let response = client
            .post(format!("{base}/v1/recordings"))
            .json(&json!({
                "source": "upload",
                "expected_size_bytes": 4,
                "track_relationships": invalid,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
        let response = client
            .post(format!("{base}/v1/sessions"))
            .json(&json!({"track_relationships": invalid}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
    }
    let default_created: Value = client
        .post(format!("{base}/v1/recordings"))
        .json(&json!({"source": "upload", "expected_size_bytes": 4}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(default_created["track_relationships"], json!([]));
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn echo_utterances_are_hidden_by_default_and_reviewable() {
    let (_lock, server, base, store, root) = test_server().await;
    let client = reqwest::Client::new();
    let bytes = b"audio bytes".to_vec();
    let created: Value = client
        .post(format!("{base}/v1/recordings"))
        .json(&json!({
            "source": "upload",
            "media_type": "audio/wav",
            "expected_size_bytes": bytes.len(),
            "checksum_sha256": sap_server::upload::sha256_hex(&bytes),
            "track_relationships": relationship(),
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = created["id"].as_str().unwrap();
    let session_id = SessionId(
        created["session_id"]
            .as_str()
            .unwrap()
            .parse::<uuid::Uuid>()
            .unwrap(),
    );
    let frame = sap_server::upload::encode_chunk(0, 0, 0, &bytes);
    client
        .post(format!("{base}/v1/recordings/{id}/chunks"))
        .body(frame)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    client
        .post(format!("{base}/v1/recordings/{id}/finalize"))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let job_id: uuid::Uuid =
        sqlx::query_scalar("SELECT job_id FROM session_jobs WHERE session_id = $1 LIMIT 1")
            .bind(session_id.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
    let transcript = json!({
        "status": "final",
        "language": "en",
        "utterances": [
            {
                "id": uuid::Uuid::new_v4(),
                "start_ms": 0,
                "end_ms": 100,
                "text": "real words",
                "speaker": {"id": "local", "external_id": "u1", "name": "Local"},
                "words": []
            },
            {
                "id": uuid::Uuid::new_v4(),
                "start_ms": 1100,
                "end_ms": 1600,
                "text": "echo words",
                "speaker": {"id": "local", "external_id": "u1", "name": "Local"},
                "words": [],
                "echo": {
                    "reason": "matches delayed remote track audio and text",
                    "delay_ms": 100,
                    "level_db": -12.0,
                    "residual_ratio": 0.05,
                    "text_similarity": 0.95
                }
            }
        ]
    });
    let owner = sap_server::auth::LOCAL_OWNER;
    sqlx::query(
        "INSERT INTO transcripts \
         (id, job_id, session_id, status, content, stream_id, channel_index, tenant_id, app_id) \
         VALUES ($1, $2, $3, 'final', $4, 0, 0, $5, $6)",
    )
    .bind(uuid::Uuid::new_v4())
    .bind(job_id)
    .bind(session_id.0)
    .bind(&transcript)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query("UPDATE jobs SET status = 'succeeded' WHERE id = $1")
        .bind(job_id)
        .execute(store.pool())
        .await
        .unwrap();

    let snapshot: Value = client
        .get(format!("{base}/v1/recordings/{id}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let utterances = snapshot["parts"][0]["transcript"]["utterances"]
        .as_array()
        .unwrap();
    assert_eq!(utterances.len(), 1);
    assert_eq!(utterances[0]["text"], "real words");

    let default_transcript: Value = client
        .get(format!("{base}/v1/recordings/{id}/transcript"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        default_transcript["parts"][0]["transcript"]["utterances"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let review: Value = client
        .get(format!(
            "{base}/v1/recordings/{id}/transcript?include_echo=true"
        ))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let utterances = review["parts"][0]["transcript"]["utterances"]
        .as_array()
        .unwrap();
    assert_eq!(utterances.len(), 2);
    assert_eq!(utterances[1]["text"], "echo words");
    assert_eq!(utterances[1]["speaker"]["name"], "Local");
    assert!(
        utterances[1]["echo"]["reason"]
            .as_str()
            .unwrap()
            .contains("remote")
    );

    let session_default: Value = client
        .get(format!("{base}/v1/sessions/{session_id}/transcript"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        session_default["transcript"]["utterances"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let session_review: Value = client
        .get(format!(
            "{base}/v1/sessions/{session_id}/transcript?include_echo=true"
        ))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        session_review["transcript"]["utterances"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let reviews: Value = client
        .get(format!(
            "{base}/v1/recordings/{id}/transcript/revisions?include_echo=true"
        ))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        reviews["revisions"][0]["transcript"]["utterances"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let audio_id = uuid::Uuid::new_v4();
    sqlx::query(
        "INSERT INTO audio_objects \
         (id, destination, object_key, media_type, size_bytes, tenant_id, app_id) \
         VALUES ($1, 'local', 'job-test.wav', 'audio/wav', 4, $2, $3)",
    )
    .bind(audio_id)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query("UPDATE jobs SET audio_id = $1 WHERE id = $2")
        .bind(audio_id)
        .bind(job_id)
        .execute(store.pool())
        .await
        .unwrap();
    let job: Value = client
        .get(format!("{base}/v1/jobs/{job_id}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let job_utterances = job["result"]["utterances"].as_array().unwrap();
    assert_eq!(job_utterances.len(), 1);
    assert_eq!(job_utterances[0]["text"], "real words");

    let default_revisions: Value = client
        .get(format!("{base}/v1/recordings/{id}/transcript/revisions"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        default_revisions["revisions"][0]["transcript"]["utterances"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn snapshot_list_and_transcript_report_processing_while_echo_is_active() {
    let (_lock, server, base, store, root) = test_server().await;
    let client = reqwest::Client::new();
    let created: Value = client
        .post(format!("{base}/v1/recordings"))
        .json(&json!({
            "source": "upload",
            "expected_size_bytes": 4,
            "track_relationships": relationship(),
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = created["id"].as_str().unwrap();
    let session_id = SessionId(
        created["session_id"]
            .as_str()
            .unwrap()
            .parse::<uuid::Uuid>()
            .unwrap(),
    );
    let owner = sap_server::auth::LOCAL_OWNER;
    sqlx::query("UPDATE sessions SET status = 'closed', closed_at = now() WHERE id = $1")
        .bind(session_id.0)
        .execute(store.pool())
        .await
        .unwrap();
    for (stream, channel) in [(0_i32, 0_i32), (0, 1)] {
        let job_id = uuid::Uuid::new_v4();
        sqlx::query(
            "INSERT INTO jobs \
             (id, session_id, policy, status, queue, priority, tenant_id, app_id) \
             VALUES ($1, $2, '{}'::jsonb, 'succeeded', 'default', 0, $3, $4)",
        )
        .bind(job_id)
        .bind(session_id.0)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(store.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO session_jobs \
             (session_id, stream_id, channel_index, job_id, tenant_id, app_id) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(session_id.0)
        .bind(stream)
        .bind(channel)
        .bind(job_id)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(store.pool())
        .await
        .unwrap();
        let content = json!({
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
             (id, job_id, session_id, status, content, stream_id, channel_index, \
              tenant_id, app_id) \
             VALUES ($1, $2, $3, 'final', $4, $5, $6, $7, $8)",
        )
        .bind(uuid::Uuid::new_v4())
        .bind(job_id)
        .bind(session_id.0)
        .bind(&content)
        .bind(stream)
        .bind(channel)
        .bind(owner.tenant_id.0)
        .bind(owner.app_id.0)
        .execute(store.pool())
        .await
        .unwrap();
    }
    let echo_job = uuid::Uuid::new_v4();
    sqlx::query(
        "INSERT INTO jobs \
         (id, session_id, policy, status, queue, priority, tenant_id, app_id) \
         VALUES ($1, $2, '{}'::jsonb, 'queued', 'default', 0, $3, $4)",
    )
    .bind(echo_job)
    .bind(session_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO work_items \
         (id, job_id, kind, input, status, max_attempts, queue, priority, tenant_id, app_id) \
         VALUES ($1, $2, 'track_echo', $3, 'pending', 3, 'default', 0, $4, $5)",
    )
    .bind(sap_domain::WorkId::new().0)
    .bind(echo_job)
    .bind(json!({
        "session_id": session_id,
        "relationship": relationship()[0],
    }))
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .execute(store.pool())
    .await
    .unwrap();

    let snapshot: Value = client
        .get(format!("{base}/v1/recordings/{id}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snapshot["status"], "processing");
    let list: Value = client
        .get(format!("{base}/v1/recordings"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["items"][0]["status"], "processing");
    let transcript: Value = client
        .get(format!("{base}/v1/recordings/{id}/transcript"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(transcript["status"], "processing");
    let retry = client
        .post(format!("{base}/v1/recordings/{id}/transcriptions"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(retry.status(), reqwest::StatusCode::CONFLICT);
    let message = retry.text().await.unwrap();
    assert!(
        message.contains("echo post-processing is still running"),
        "{message}"
    );

    sqlx::query("UPDATE work_items SET status = 'succeeded' WHERE job_id = $1")
        .bind(echo_job)
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE jobs SET status = 'succeeded' WHERE id = $1")
        .bind(echo_job)
        .execute(store.pool())
        .await
        .unwrap();
    let snapshot: Value = client
        .get(format!("{base}/v1/recordings/{id}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snapshot["status"], "ready");
    let list: Value = client
        .get(format!("{base}/v1/recordings"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["items"][0]["status"], "ready");
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}
