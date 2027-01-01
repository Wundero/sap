use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{
    ApiKeyId, AppId, AudioObject, AudioObjectId, DraftMode, RecordingSource, ResourceOwner,
    TenantId, UsageQuality,
};
use sap_server::api::{self, AppState};
use sap_server::auth::{AuthMode, AuthService, all_scopes, generate_api_key, hash_credential};
use sap_store::{NewUsageRecord, Store};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

struct TestServer {
    store: Store,
    audio_stores: AudioStoreRegistry,
    client: reqwest::Client,
    base: String,
    root: std::path::PathBuf,
    server: tokio::task::JoinHandle<()>,
}

async fn setup() -> TestServer {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let root = std::env::temp_dir().join(format!("sap-privacy-test-{}", Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let audio_stores = AudioStoreRegistry::new("local", stores).unwrap();
    let state = AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        cluster: None,
        shutdown: Default::default(),
        store: store.clone(),
        auth: AuthService::new(store.clone(), AuthMode::Required),
        audio_stores: audio_stores.clone(),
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
        scheduling: Default::default(),
        email: None,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server =
        tokio::spawn(async move { axum::serve(listener, api::router(state)).await.unwrap() });
    TestServer {
        store,
        audio_stores,
        client: reqwest::Client::new(),
        base: format!("http://{address}"),
        root,
        server,
    }
}

async fn create_owner(store: &Store, label: &str) -> (TenantId, AppId, ResourceOwner, String) {
    let suffix = Uuid::new_v4().simple().to_string();
    let tenant = TenantId::new();
    store
        .create_tenant(tenant, &format!("privacy-{label}-{suffix}"))
        .await
        .unwrap();
    let app = AppId::new();
    store
        .create_app(app, tenant, &format!("privacy-{label}-app-{suffix}"))
        .await
        .unwrap();
    store.allow_destination(app, "local").await.unwrap();
    let principal = store.app_principal(app).await.unwrap().unwrap();
    let key = generate_api_key("sapk_");
    store
        .create_api_key(
            ApiKeyId::new(),
            principal,
            &hash_credential(&key),
            "member",
            &all_scopes().into_iter().collect::<Vec<_>>(),
            None,
        )
        .await
        .unwrap();
    (
        tenant,
        app,
        ResourceOwner {
            tenant_id: tenant,
            app_id: app,
        },
        key,
    )
}

async fn put_file(server: &TestServer, key: &str, bytes: &[u8]) {
    let path = server.root.join(key);
    tokio::fs::create_dir_all(path.parent().unwrap())
        .await
        .unwrap();
    let mut file = tokio::fs::File::create(path).await.unwrap();
    file.write_all(bytes).await.unwrap();
    file.flush().await.unwrap();
}

async fn seed_user_content(
    server: &TestServer,
    owner: ResourceOwner,
    user_ref: &str,
) -> (Uuid, Uuid, AudioObjectId, Uuid, Uuid, Uuid) {
    let store = &server.store;
    let session = store
        .create_session(owner, "local", DraftMode::Server, "audio/wav", json!({}))
        .await
        .unwrap();
    store
        .set_session_user_ref(owner, session, user_ref)
        .await
        .unwrap();
    let recording = store
        .create_recording(
            owner,
            session,
            RecordingSource::Upload,
            Some("secret title"),
            Some(5),
            None,
        )
        .await
        .unwrap();
    let audio = AudioObject {
        id: AudioObjectId::new(),
        destination: "local".into(),
        object_key: format!("rec-{}-{}", user_ref, Uuid::new_v4()),
        media_type: "audio/wav".into(),
        size_bytes: 5,
    };
    store
        .create_audio_linked(owner, &audio, session)
        .await
        .unwrap();
    put_file(server, &audio.object_key, b"audio").await;
    sqlx::query(
        "INSERT INTO transcripts \
         (id, session_id, audio_id, status, content, tenant_id, app_id) \
         VALUES ($1, $2, $3, 'final', $4, $5, $6)",
    )
    .bind(Uuid::now_v7())
    .bind(session.0)
    .bind(audio.id.0)
    .bind(json!({"utterances": [{"text": "secret transcript"}]}))
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .execute(store.pool())
    .await
    .unwrap();

    let conv_session = store
        .create_session(owner, "local", DraftMode::Server, "audio/webm", json!({}))
        .await
        .unwrap();
    store
        .set_session_user_ref(owner, conv_session, user_ref)
        .await
        .unwrap();
    let conversation = store
        .create_conversation(owner, conv_session, json!({"voice": "v"}))
        .await
        .unwrap();
    store
        .add_turn(owner, conversation, "secret user turn", "secret reply")
        .await
        .unwrap();

    let tts_id = Uuid::now_v7();
    store
        .create_tts_request_for_user(owner, tts_id, Some(user_ref))
        .await
        .unwrap();

    let speaker = store
        .create_speaker_for_user(
            owner,
            &format!("speaker-{user_ref}"),
            Some("Secret Name"),
            &["Secret".into()],
            Some(user_ref),
        )
        .await
        .unwrap();
    let sample_audio = AudioObject {
        id: AudioObjectId::new(),
        destination: "local".into(),
        object_key: format!("speaker-{}-{}", user_ref, Uuid::new_v4()),
        media_type: "audio/wav".into(),
        size_bytes: 5,
    };
    put_file(server, &sample_audio.object_key, b"voice").await;
    store
        .add_speaker_sample(owner, speaker, &sample_audio, &[0.5, 0.25], "test-model")
        .await
        .unwrap();
    let _sample_id: Uuid =
        sqlx::query_scalar("SELECT id FROM speaker_samples WHERE speaker_id = $1")
            .bind(speaker.0)
            .fetch_one(store.pool())
            .await
            .unwrap();

    store
        .append_usage_record(
            &NewUsageRecord::new(
                owner,
                "transcribe",
                sap_domain::usage_dimensions::AUDIO_SECONDS,
                1.5,
                UsageQuality::Measured,
            )
            .key(format!("privacy-test:{recording}:audio"))
            .user_ref(Some(user_ref))
            .recording(recording.0)
            .session(session.0)
            .resource("recording", recording.0),
        )
        .await
        .unwrap();
    (
        recording.0,
        session.0,
        audio.id,
        conversation.0,
        tts_id,
        speaker.0,
    )
}

fn find_key(value: &Value, needle: &str) -> bool {
    match value {
        Value::Object(map) => {
            map.keys().any(|key| key.eq_ignore_ascii_case(needle))
                || map.values().any(|child| find_key(child, needle))
        }
        Value::Array(items) => items.iter().any(|child| find_key(child, needle)),
        _ => false,
    }
}

async fn wait_job(server: &TestServer, key: &str, job: &str) -> Value {
    for _ in 0..100 {
        let value: Value = server
            .client
            .get(format!("{}/v1/privacy/jobs/{job}", server.base))
            .bearer_auth(key)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        if matches!(value["status"].as_str(), Some("completed" | "failed")) {
            return value;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("privacy job did not finish");
}

#[tokio::test]
async fn app_scoped_export_contents_exclusions_links_and_isolation() {
    let server = setup().await;
    let (_tenant, _app, owner, key) = create_owner(&server.store, "export").await;
    let (_other_tenant, _other_app, other_owner, other_key) =
        create_owner(&server.store, "export-other").await;
    let (recording, _session, _audio, conversation, tts, speaker) =
        seed_user_content(&server, owner, "alice").await;
    seed_user_content(&server, other_owner, "alice").await;

    let response = server
        .client
        .post(format!("{}/v1/privacy/exports", server.base))
        .bearer_auth(&key)
        .header("Sap-User-Reference", "alice")
        .header("Idempotency-Key", "export-alice-1")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::ACCEPTED);
    let created: Value = response.json().await.unwrap();
    let job_id = created["id"].as_str().unwrap().to_owned();
    let replay: Value = server
        .client
        .post(format!("{}/v1/privacy/exports", server.base))
        .bearer_auth(&key)
        .header("Sap-User-Reference", "alice")
        .header("Idempotency-Key", "export-alice-1")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay["id"], job_id);
    let job = wait_job(&server, &key, &job_id).await;
    assert_eq!(job["status"], "completed", "{job}");
    assert_eq!(
        job["download_url"].as_str(),
        Some(format!("/v1/privacy/exports/{job_id}/download").as_str())
    );

    // Another app cannot read the job or download the archive.
    assert_eq!(
        server
            .client
            .get(format!("{}/v1/privacy/jobs/{job_id}", server.base))
            .bearer_auth(&other_key)
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::NOT_FOUND
    );
    assert_eq!(
        server
            .client
            .get(format!(
                "{}/v1/privacy/exports/{job_id}/download",
                server.base
            ))
            .bearer_auth(&other_key)
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::NOT_FOUND
    );

    let archive: Value = server
        .client
        .get(format!(
            "{}/v1/privacy/exports/{job_id}/download",
            server.base
        ))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(archive["recordings"].as_array().unwrap().len(), 1);
    assert_eq!(archive["recordings"][0]["id"], recording.to_string());
    assert_eq!(archive["recordings"][0]["title"], "secret title");
    assert_eq!(
        archive["recordings"][0]["transcripts"][0]["content"]["utterances"][0]["text"],
        "secret transcript"
    );
    assert_eq!(archive["conversations"].as_array().unwrap().len(), 1);
    assert_eq!(archive["conversations"][0]["id"], conversation.to_string());
    assert_eq!(
        archive["conversations"][0]["turns"][0]["user_text"],
        "secret user turn"
    );
    assert_eq!(archive["speech_requests"].as_array().unwrap().len(), 1);
    assert_eq!(archive["speech_requests"][0]["id"], tts.to_string());
    assert_eq!(archive["speakers"].as_array().unwrap().len(), 1);
    assert_eq!(archive["speakers"][0]["id"], speaker.to_string());
    assert_eq!(
        archive["speakers"][0]["samples"].as_array().unwrap().len(),
        1
    );
    for forbidden in ["usage", "cost", "billing", "amount", "price"] {
        assert!(
            !find_key(&archive, forbidden),
            "export must not include {forbidden}: {archive}"
        );
    }

    let audio_url = archive["recordings"][0]["audio"][0]["url"]
        .as_str()
        .expect("short-lived audio link");
    let audio_response = server
        .client
        .get(format!("{}{audio_url}", server.base))
        .send()
        .await
        .unwrap();
    assert_eq!(audio_response.status(), reqwest::StatusCode::OK);
    assert_eq!(audio_response.bytes().await.unwrap().as_ref(), b"audio");

    // Other app's same reference is still isolated and exportable separately.
    let other_created: Value = server
        .client
        .post(format!("{}/v1/privacy/exports", server.base))
        .bearer_auth(&other_key)
        .header("Sap-User-Reference", "alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let other_job = wait_job(&server, &other_key, other_created["id"].as_str().unwrap()).await;
    assert_eq!(other_job["status"], "completed");
    assert_ne!(
        server.store.resolve_app_user(owner, "alice").await.unwrap(),
        server
            .store
            .resolve_app_user(other_owner, "alice")
            .await
            .unwrap()
    );

    // Expired audio links stop working.
    sqlx::query(
        "UPDATE privacy_audio_links SET expires_at = now() - interval '1 minute' WHERE job_id = $1",
    )
    .bind(Uuid::parse_str(&job_id).unwrap())
    .execute(server.store.pool())
    .await
    .unwrap();
    assert_eq!(
        server
            .client
            .get(format!("{}{audio_url}", server.base))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::NOT_FOUND
    );
    let _ = tokio::fs::remove_dir_all(&server.root).await;
    server.server.abort();
}

#[tokio::test]
async fn deletion_removes_content_mapping_and_keeps_unattributed_usage_and_audit() {
    let server = setup().await;
    let (_tenant, app, owner, key) = create_owner(&server.store, "delete").await;
    let (_other_tenant, _other_app, other_owner, other_key) =
        create_owner(&server.store, "delete-other").await;
    let (recording, _session, _audio, conversation, tts, speaker) =
        seed_user_content(&server, owner, "alice").await;
    let other_before = {
        let (other_recording, _, _, _, _, _) =
            seed_user_content(&server, other_owner, "alice").await;
        other_recording
    };
    let old_user_id = server.store.resolve_app_user(owner, "alice").await.unwrap();

    let created: Value = server
        .client
        .post(format!("{}/v1/privacy/deletions", server.base))
        .bearer_auth(&key)
        .header("Sap-User-Reference", "alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let job_id = created["id"].as_str().unwrap().to_owned();
    let job = wait_job(&server, &key, &job_id).await;
    assert_eq!(job["status"], "completed", "{job}");
    assert_ne!(job["result"]["deleted_content_rows"].as_u64(), Some(0));

    let store = &server.store;
    let table_queries = [
        (
            "recordings",
            "SELECT count(*) FROM recordings WHERE tenant_id = $1 AND app_id = $2",
        ),
        (
            "sessions",
            "SELECT count(*) FROM sessions WHERE tenant_id = $1 AND app_id = $2",
        ),
        (
            "transcripts",
            "SELECT count(*) FROM transcripts WHERE tenant_id = $1 AND app_id = $2",
        ),
        (
            "conversations",
            "SELECT count(*) FROM conversations WHERE tenant_id = $1 AND app_id = $2",
        ),
        (
            "tts_requests",
            "SELECT count(*) FROM tts_requests WHERE tenant_id = $1 AND app_id = $2",
        ),
        (
            "speakers",
            "SELECT count(*) FROM speakers WHERE tenant_id = $1 AND app_id = $2",
        ),
        (
            "speaker_samples",
            "SELECT count(*) FROM speaker_samples WHERE tenant_id = $1 AND app_id = $2",
        ),
        (
            "audio_objects",
            "SELECT count(*) FROM audio_objects WHERE tenant_id = $1 AND app_id = $2",
        ),
    ];
    for (table, query) in table_queries {
        let count: i64 = sqlx::query_scalar(query)
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(count, 0, "{table} should be deleted");
    }
    let _ = recording;
    let _ = conversation;
    let _ = tts;
    let _ = speaker;
    let mapping: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM principals WHERE tenant_id = $1 AND app_id = $2 AND external_ref = 'alice'",
    )
    .bind(owner.tenant_id.0)
    .bind(app.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(mapping, 0);
    let new_user_id = store.resolve_app_user(owner, "alice").await.unwrap();
    assert_ne!(old_user_id, new_user_id);

    let usage_user: Option<Uuid> = sqlx::query_scalar(
        "SELECT app_user_id FROM usage_records WHERE tenant_id = $1 AND app_id = $2 LIMIT 1",
    )
    .bind(owner.tenant_id.0)
    .bind(app.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(usage_user, Some(old_user_id));
    let storage_refs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM storage_objects WHERE tenant_id = $1 AND app_id = $2 AND user_ref IS NOT NULL",
    )
    .bind(owner.tenant_id.0)
    .bind(app.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(storage_refs, 0);
    let deleted_storage: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM storage_objects WHERE tenant_id = $1 AND app_id = $2 AND status = 'deleted'",
    )
    .bind(owner.tenant_id.0)
    .bind(app.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(deleted_storage >= 2);

    let audit_rows: Vec<Value> = sqlx::query_scalar(
        "SELECT details FROM admin_audit WHERE tenant_id = $1 AND target_type = 'privacy_job'",
    )
    .bind(owner.tenant_id.0)
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert!(!audit_rows.is_empty());
    for details in audit_rows {
        let text = details.to_string();
        for secret in [
            "alice",
            "secret title",
            "secret transcript",
            "secret user turn",
        ] {
            assert!(!text.contains(secret), "audit leaked {secret}: {text}");
        }
    }

    // The other app's same user reference is untouched.
    assert!(
        store
            .get_recording(other_owner, sap_domain::RecordingId(other_before))
            .await
            .unwrap()
            .is_some()
    );
    let other_export: Value = server
        .client
        .post(format!("{}/v1/privacy/exports", server.base))
        .bearer_auth(&other_key)
        .header("Sap-User-Reference", "alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let other_job = wait_job(&server, &other_key, other_export["id"].as_str().unwrap()).await;
    assert_eq!(other_job["status"], "completed");
    let _ = tokio::fs::remove_dir_all(&server.root).await;
    server.server.abort();
}

#[tokio::test]
async fn deletion_blocks_new_work_cancels_active_and_is_retryable() {
    let server = setup().await;
    let (_tenant, _app, owner, key) = create_owner(&server.store, "active").await;
    let session = server
        .store
        .create_session(owner, "local", DraftMode::Server, "audio/wav", json!({}))
        .await
        .unwrap();
    server
        .store
        .set_session_user_ref(owner, session, "bob")
        .await
        .unwrap();
    server
        .store
        .add_session_chunk(owner, session, 0, 0, 0, "chunk-bob", 4)
        .await
        .unwrap();
    put_file(&server, "chunk-bob", b"data").await;
    let tts = Uuid::now_v7();
    server
        .store
        .create_tts_request_for_user(owner, tts, Some("bob"))
        .await
        .unwrap();
    let job = server
        .store
        .create_privacy_job(owner, "deletion", "bob")
        .await
        .unwrap();
    assert!(
        server
            .store
            .user_deletion_pending(owner, "bob")
            .await
            .unwrap()
    );
    let blocked = server
        .client
        .post(format!("{}/v1/recordings", server.base))
        .bearer_auth(&key)
        .header("Sap-User-Reference", "bob")
        .json(&json!({
            "source": "upload",
            "expected_size_bytes": 4,
            "policy": {}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), reqwest::StatusCode::CONFLICT);

    // Simulate a crash-expired lease and retry claim.
    sqlx::query(
        "UPDATE privacy_jobs SET status = 'running', lease_owner = 'dead', \
            lease_expires_at = now() - interval '1 minute', updated_at = now() - interval '2 minutes' \
         WHERE id = $1",
    )
    .bind(job.id)
    .execute(server.store.pool())
    .await
    .unwrap();
    let claimed = server
        .store
        .claim_privacy_job_by_id(job.id, "retry-worker", 30)
        .await
        .unwrap()
        .expect("expired lease reclaims");
    assert_eq!(claimed.attempts, 1);
    // A crash leaves a failed job retryable through the public retry endpoint.
    sqlx::query("UPDATE privacy_jobs SET status = 'failed', error = 'simulated', lease_owner = NULL, lease_expires_at = NULL WHERE id = $1")
        .bind(job.id)
        .execute(server.store.pool())
        .await
        .unwrap();
    let retry_response = server
        .client
        .post(format!("{}/v1/privacy/jobs/{}/retry", server.base, job.id))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();
    assert_eq!(retry_response.status(), reqwest::StatusCode::OK);
    let _retry: Value = retry_response.json().await.unwrap();
    assert_eq!(_retry["status"], "pending");
    let done = wait_job(&server, &key, &job.id.to_string()).await;
    assert_eq!(done["status"], "completed", "{done}");
    assert!(
        !server
            .store
            .user_deletion_pending(owner, "bob")
            .await
            .unwrap()
    );
    assert!(
        server
            .store
            .get_session(owner, session)
            .await
            .unwrap()
            .is_none()
    );
    let tts_rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tts_requests WHERE id = $1 AND cancelled = true")
            .bind(tts)
            .fetch_one(server.store.pool())
            .await
            .unwrap();
    assert_eq!(tts_rows, 0, "expired speech request is removed");
    let _ = tokio::fs::remove_dir_all(&server.root).await;
    server.server.abort();
}

#[tokio::test]
async fn external_lifecycle_deletion_is_unavailable_and_wins_over_privacy_deletion() {
    let server = setup().await;
    let (_tenant, _app, owner, key) = create_owner(&server.store, "external").await;
    let (recording, _session, audio_id, _, _, _) = seed_user_content(&server, owner, "carol").await;
    let audio = server
        .store
        .get_audio(owner, audio_id)
        .await
        .unwrap()
        .unwrap();
    let removed = server.root.join(&audio.object_key);
    tokio::fs::remove_file(&removed).await.unwrap();
    let outcome = server
        .store
        .mark_storage_object_missing_by_key(&audio.destination, &audio.object_key)
        .await
        .unwrap()
        .expect("external deletion recorded");
    let external_deleted_at = outcome.deleted_at.unwrap();
    sqlx::query(
        "UPDATE storage_objects SET created_at = now() - interval '2 hours', \
            last_seen_at = now() - interval '1 hour', last_metered_at = now() - interval '1 hour' \
         WHERE destination = $1 AND object_key = $2",
    )
    .bind(&audio.destination)
    .bind(&audio.object_key)
    .execute(server.store.pool())
    .await
    .unwrap();

    let created: Value = server
        .client
        .post(format!("{}/v1/privacy/exports", server.base))
        .bearer_auth(&key)
        .header("Sap-User-Reference", "carol")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let job = wait_job(&server, &key, created["id"].as_str().unwrap()).await;
    assert_eq!(job["status"], "completed");
    let archive: Value = server
        .client
        .get(format!(
            "{}/v1/privacy/exports/{}/download",
            server.base,
            created["id"].as_str().unwrap()
        ))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let audio_entry = &archive["recordings"][0]["audio"][0];
    assert_eq!(audio_entry["available"], false);
    assert!(audio_entry.get("url").is_none());

    let deletion: Value = server
        .client
        .post(format!("{}/v1/privacy/deletions", server.base))
        .bearer_auth(&key)
        .header("Sap-User-Reference", "carol")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let done = wait_job(&server, &key, deletion["id"].as_str().unwrap()).await;
    assert_eq!(done["status"], "completed", "{done}");
    assert!(
        server
            .store
            .get_recording(owner, sap_domain::RecordingId(recording))
            .await
            .unwrap()
            .is_none()
    );
    let (source, deleted_at): (Option<String>, String) = sqlx::query_as(
        "SELECT deletion_source, to_char(deleted_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') FROM storage_objects WHERE destination = $1 AND object_key = $2",
    )
    .bind(&audio.destination)
    .bind(&audio.object_key)
    .fetch_one(server.store.pool())
    .await
    .unwrap();
    assert_eq!(source.as_deref(), Some("external_lifecycle"));
    assert_eq!(deleted_at, external_deleted_at);
    let _ = tokio::fs::remove_dir_all(&server.root).await;
    server.server.abort();
}

#[tokio::test]
async fn retention_expiry_per_class_and_tenant_override() {
    use sap_server::config::AuditConfig;
    use sap_server::retention::{RetentionDefaults, prune_once};
    use sap_server::settings::SettingsRuntime;

    let server = setup().await;
    let (_tenant, app, owner, key) = create_owner(&server.store, "retention").await;
    let store = &server.store;

    // Old and recent content for each class.
    let old_session = store
        .create_session(owner, "local", DraftMode::Server, "audio/wav", json!({}))
        .await
        .unwrap();
    let old_recording = store
        .create_recording(
            owner,
            old_session,
            RecordingSource::Upload,
            None,
            Some(1),
            None,
        )
        .await
        .unwrap();
    let new_session = store
        .create_session(owner, "local", DraftMode::Server, "audio/wav", json!({}))
        .await
        .unwrap();
    let new_recording = store
        .create_recording(
            owner,
            new_session,
            RecordingSource::Upload,
            None,
            Some(1),
            None,
        )
        .await
        .unwrap();
    sqlx::query("UPDATE recordings SET created_at = now() - interval '2 days' WHERE id = $1")
        .bind(old_recording.0)
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE sessions SET status = 'closed', closed_at = now() - interval '2 days' WHERE id = $1")
        .bind(old_session.0)
        .execute(store.pool())
        .await
        .unwrap();

    let old_conv_session = store
        .create_session(owner, "local", DraftMode::Server, "audio/webm", json!({}))
        .await
        .unwrap();
    let old_conv = store
        .create_conversation(owner, old_conv_session, json!({}))
        .await
        .unwrap();
    store.stop_conversation(owner, old_conv).await.unwrap();
    sqlx::query("UPDATE conversations SET stopped_at = now() - interval '2 days' WHERE id = $1")
        .bind(old_conv.0)
        .execute(store.pool())
        .await
        .unwrap();
    let new_conv_session = store
        .create_session(owner, "local", DraftMode::Server, "audio/webm", json!({}))
        .await
        .unwrap();
    let new_conv = store
        .create_conversation(owner, new_conv_session, json!({}))
        .await
        .unwrap();
    store.stop_conversation(owner, new_conv).await.unwrap();

    let old_tts = Uuid::now_v7();
    store
        .create_tts_request_for_user(owner, old_tts, Some("u"))
        .await
        .unwrap();
    sqlx::query("UPDATE tts_requests SET created_at = now() - interval '2 days' WHERE id = $1")
        .bind(old_tts)
        .execute(store.pool())
        .await
        .unwrap();
    let new_tts = Uuid::now_v7();
    store
        .create_tts_request_for_user(owner, new_tts, Some("u"))
        .await
        .unwrap();

    let old_speaker = store
        .create_speaker(owner, "old-speaker", None, &[])
        .await
        .unwrap();
    let old_sample_audio = AudioObject {
        id: AudioObjectId::new(),
        destination: "local".into(),
        object_key: format!("old-sample-{}", Uuid::new_v4()),
        media_type: "audio/wav".into(),
        size_bytes: 1,
    };
    put_file(&server, &old_sample_audio.object_key, b"x").await;
    store
        .add_speaker_sample(owner, old_speaker, &old_sample_audio, &[0.1, 0.2], "m")
        .await
        .unwrap();
    sqlx::query(
        "UPDATE speaker_samples SET created_at = now() - interval '2 days' WHERE speaker_id = $1",
    )
    .bind(old_speaker.0)
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query("UPDATE speakers SET created_at = now() - interval '2 days' WHERE id = $1")
        .bind(old_speaker.0)
        .execute(store.pool())
        .await
        .unwrap();
    let new_speaker = store
        .create_speaker(owner, "new-speaker", None, &[])
        .await
        .unwrap();

    // Tenant override sets all content classes to 1 second; new rows stay.
    let mut retention = std::collections::BTreeMap::new();
    retention.insert("recordings".to_owned(), 1_u64);
    retention.insert("conversations".to_owned(), 1_u64);
    retention.insert("speech_requests".to_owned(), 1_u64);
    retention.insert("speaker_samples".to_owned(), 1_u64);
    store
        .upsert_tenant_setting_override_with_retention(
            owner.tenant_id,
            &std::collections::BTreeMap::new(),
            None,
            None,
            None,
            &[],
            &retention,
            Some("test"),
            Some("test"),
        )
        .await
        .unwrap();

    // Old usage detail/rollup and admin audit rows use global fallback.
    store
        .append_usage_record(
            &NewUsageRecord::new(
                owner,
                "transcribe",
                sap_domain::usage_dimensions::AUDIO_SECONDS,
                1.0,
                UsageQuality::Measured,
            )
            .key("retention:old-usage"),
        )
        .await
        .unwrap();
    sqlx::query(
        "UPDATE usage_records SET occurred_at = now() - interval '2 days' \
         WHERE tenant_id = $1 AND idempotency_key = 'retention:old-usage'",
    )
    .bind(owner.tenant_id.0)
    .execute(store.pool())
    .await
    .unwrap();
    store.rebuild_usage_rollups(None, None).await.unwrap();
    sqlx::query(
        "UPDATE usage_rollups SET bucket_start = now() - interval '2 days' WHERE tenant_id = $1",
    )
    .bind(owner.tenant_id.0)
    .execute(store.pool())
    .await
    .unwrap();
    let app_principal = store.app_principal(app).await.unwrap().unwrap();
    store
        .record_admin_audit(&sap_store::NewAdminAudit {
            actor_principal_id: app_principal,
            actor_key_id: None,
            reported_actor: None,
            tenant_id: Some(owner.tenant_id),
            action: "retention.old".into(),
            target_type: "test".into(),
            target_id: "old".into(),
            details: json!({}),
        })
        .await
        .unwrap();
    sqlx::query(
        "UPDATE admin_audit SET created_at = now() - interval '2 days' WHERE tenant_id = $1 AND action = 'retention.old'",
    )
    .bind(owner.tenant_id.0)
    .execute(store.pool())
    .await
    .unwrap();

    let defaults = RetentionDefaults {
        recordings: 60,
        conversations: 60,
        speech_requests: 60,
        speaker_samples: 60,
        usage_detail: 60,
        usage_rollup: 60,
    };
    let settings = SettingsRuntime::default();
    prune_once(store, &server.audio_stores, &defaults, &settings)
        .await
        .unwrap();
    store
        .prune_audit_records(Duration::from_secs(60))
        .await
        .unwrap();

    assert!(
        store
            .get_recording(owner, old_recording)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .get_recording(owner, new_recording)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM conversations WHERE id = $1")
            .bind(old_conv.0)
            .fetch_one(store.pool())
            .await
            .unwrap(),
        0
    );
    assert!(
        store
            .get_conversation(owner, new_conv)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM tts_requests WHERE id = $1")
            .bind(old_tts)
            .fetch_one(store.pool())
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM tts_requests WHERE id = $1")
            .bind(new_tts)
            .fetch_one(store.pool())
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM speakers WHERE id = $1")
            .bind(old_speaker.0)
            .fetch_one(store.pool())
            .await
            .unwrap(),
        0
    );
    assert!(
        store
            .get_speaker(owner, new_speaker)
            .await
            .unwrap()
            .is_some()
    );
    assert!(!server.root.join(old_sample_audio.object_key).exists());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM usage_records WHERE tenant_id = $1 AND idempotency_key = 'retention:old-usage'")
            .bind(owner.tenant_id.0)
            .fetch_one(store.pool())
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM usage_rollups WHERE tenant_id = $1")
            .bind(owner.tenant_id.0)
            .fetch_one(store.pool())
            .await
            .unwrap(),
        0
    );

    // Admin tenant settings API accepts and returns retention overrides.
    let admin = sap_server::admin::bootstrap_sysadmin(store).await.unwrap();
    let updated: Value = server
        .client
        .put(format!(
            "{}/v1/admin/tenants/{}/settings",
            server.base, owner.tenant_id
        ))
        .bearer_auth(&admin)
        .json(&json!({
            "retention": {"recordings": 30, "conversations": 20},
            "reason": "retention policy"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated["retention"]["recordings"], 30);
    assert_eq!(updated["retention"]["conversations"], 20);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM admin_audit WHERE tenant_id = $1 AND action = 'retention.old'",
        )
        .bind(owner.tenant_id.0)
        .fetch_one(store.pool())
        .await
        .unwrap(),
        0
    );
    let _ = AuditConfig::default();
    let _ = key;
    let _ = app;
    let _ = tokio::fs::remove_dir_all(&server.root).await;
    server.server.abort();
}
