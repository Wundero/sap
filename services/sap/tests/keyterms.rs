use std::collections::HashMap;
use std::sync::Arc;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{ApiKeyId, AppId, ConversationId, ResourceOwner, SessionId, TenantId};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, all_scopes, generate_api_key, hash_credential};
use sap_store::Store;
use serde_json::{Value, json};

#[tokio::test]
async fn jobs_sessions_and_recordings_accept_and_bound_keyterms_and_prompt() {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect(&url).await.unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424260)")
        .execute(&mut *db_lock)
        .await
        .unwrap();

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tenant = TenantId::new();
    store
        .create_tenant(tenant, &format!("keyterm-tenant-{suffix}"))
        .await
        .unwrap();
    let app = AppId::new();
    let principal = store
        .create_app(app, tenant, &format!("keyterm-app-{suffix}"))
        .await
        .unwrap();
    store.allow_destination(app, "local").await.unwrap();
    let secret = generate_api_key("sapk_");
    let scopes: Vec<String> = all_scopes().into_iter().collect();
    store
        .create_api_key(
            ApiKeyId::new(),
            principal,
            &hash_credential(&secret),
            "member",
            &scopes,
            None,
        )
        .await
        .unwrap();
    let owner = ResourceOwner {
        tenant_id: tenant,
        app_id: app,
    };

    let root = std::env::temp_dir().join(format!("sap-keyterm-api-{}", uuid::Uuid::new_v4()));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let app_router = api::router(api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        shutdown: Default::default(),
        store: store.clone(),
        auth: AuthService::new(store.clone(), AuthMode::Required),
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
        cluster: None,
        scheduling: Default::default(),
        audit: Default::default(),
        settings: Default::default(),
        email: None,
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app_router).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{address}");
    let policy = json!({
        "language": "en",
        "prompt": "A clinical intake conversation.",
        "keyterms": ["CBT", {"keys": ["CBT", "see BT"]}, "Dr. Smith"],
        "find_replace": [
            {"key": "CBT", "value": "Cognitive Behavioral Therapy", "replace": true, "keys": ["see BT"]},
            {"key": "cf.", "value": "compare", "replace": false}
        ],
        "mode": "legal",
        "filter_filler_words": true
    });

    // Jobs accept the fields through their policy and persist them.
    let wav = b"RIFFaudio";
    let uploaded: Value = client
        .post(format!("{base}/v1/audio"))
        .bearer_auth(&secret)
        .header("content-type", "audio/wav")
        .body(wav.to_vec())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let audio_id = uploaded["id"].as_str().unwrap().to_owned();
    let created_job: Value = client
        .post(format!("{base}/v1/jobs"))
        .bearer_auth(&secret)
        .json(&json!({"audio_id": audio_id, "policy": policy}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let job_id = created_job["id"].as_str().unwrap().parse().unwrap();
    let snapshot = store
        .get_job(owner, sap_domain::JobId(job_id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(snapshot.job.policy["prompt"], policy["prompt"]);
    assert_eq!(snapshot.job.policy["keyterms"], policy["keyterms"]);
    assert_eq!(snapshot.job.policy["find_replace"], policy["find_replace"]);
    assert_eq!(snapshot.job.policy["mode"], policy["mode"]);
    assert_eq!(
        snapshot.job.policy["filter_filler_words"],
        policy["filter_filler_words"]
    );

    // Sessions accept the fields through their policy and persist them.
    let session_response: Value = client
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(&secret)
        .json(&json!({"policy": policy}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let session_id = session_response["id"].as_str().unwrap().parse().unwrap();
    let session = store
        .get_session(owner, sap_domain::SessionId(session_id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(session.policy["prompt"], policy["prompt"]);
    assert_eq!(session.policy["keyterms"], policy["keyterms"]);
    assert_eq!(session.policy["find_replace"], policy["find_replace"]);
    assert_eq!(session.policy["mode"], policy["mode"]);
    assert_eq!(
        session.policy["filter_filler_words"],
        policy["filter_filler_words"]
    );

    // Recordings accept the fields through their policy and persist them.
    let recording: Value = client
        .post(format!("{base}/v1/recordings"))
        .bearer_auth(&secret)
        .json(&json!({
            "source": "upload",
            "expected_size_bytes": wav.len(),
            "policy": policy
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recording["policy"]["prompt"], policy["prompt"]);
    assert_eq!(recording["policy"]["keyterms"], policy["keyterms"]);
    assert_eq!(recording["policy"]["find_replace"], policy["find_replace"]);
    assert_eq!(recording["policy"]["mode"], policy["mode"]);
    assert_eq!(
        recording["policy"]["filter_filler_words"],
        policy["filter_filler_words"]
    );
    let recording_id = recording["id"].as_str().unwrap().to_owned();
    let recording_session_id = SessionId(
        recording["session_id"]
            .as_str()
            .unwrap()
            .parse::<uuid::Uuid>()
            .unwrap(),
    );

    // Conversations accept the fields through their underlying session policy.
    let conversation: Value = client
        .post(format!("{base}/v1/conversations"))
        .bearer_auth(&secret)
        .json(&json!({"policy": policy}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let conversation_id = ConversationId(
        conversation["id"]
            .as_str()
            .unwrap()
            .parse::<uuid::Uuid>()
            .unwrap(),
    );
    let conversation_session_id = SessionId(
        conversation["session_id"]
            .as_str()
            .unwrap()
            .parse::<uuid::Uuid>()
            .unwrap(),
    );
    let conversation_record = store
        .get_conversation(owner, conversation_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(conversation_record.session_id, conversation_session_id);
    let conversation_session = store
        .get_session(owner, conversation_session_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(conversation_session.policy["prompt"], policy["prompt"]);
    assert_eq!(conversation_session.policy["keyterms"], policy["keyterms"]);
    assert_eq!(
        conversation_session.policy["find_replace"],
        policy["find_replace"]
    );
    assert_eq!(conversation_session.policy["mode"], policy["mode"]);
    assert_eq!(
        conversation_session.policy["filter_filler_words"],
        policy["filter_filler_words"]
    );

    // Closing the upload recording's input session allows retry validation to run.
    store
        .close_session(owner, recording_session_id)
        .await
        .unwrap();

    // Oversized and malformed fields are rejected with generic errors that do
    // not echo patient data, on every accepting endpoint.
    let secret_term = "patient-secret-term";
    let oversized_prompt = json!({"prompt": secret_term.repeat(100)});
    let oversized_keyterms = json!({"keyterms": [secret_term.repeat(20)]});
    let malformed_keyterms = json!({"keyterms": secret_term});
    let malformed_find_replace = json!({"find_replace": [{"key": secret_term}]});
    let oversized_find_replace_key =
        json!({"find_replace": [{"key": secret_term.repeat(10), "value": "value"}]});
    let oversized_find_replace_value =
        json!({"find_replace": [{"key": "key", "value": secret_term.repeat(30)}]});
    let oversized_find_replace_entries = json!({
        "find_replace": vec![json!({"key": "key", "value": "value"}); 129]
    });
    let unknown_mode = json!({"mode": secret_term});
    let malformed_filter_filler_words = json!({"filter_filler_words": secret_term});
    for invalid in [
        &oversized_prompt,
        &oversized_keyterms,
        &malformed_keyterms,
        &malformed_find_replace,
        &oversized_find_replace_key,
        &oversized_find_replace_value,
        &oversized_find_replace_entries,
        &unknown_mode,
        &malformed_filter_filler_words,
    ] {
        let responses = [
            client
                .post(format!("{base}/v1/jobs"))
                .bearer_auth(&secret)
                .json(&json!({"audio_id": audio_id, "policy": invalid}))
                .send()
                .await
                .unwrap(),
            client
                .post(format!("{base}/v1/sessions"))
                .bearer_auth(&secret)
                .json(&json!({"policy": invalid}))
                .send()
                .await
                .unwrap(),
            client
                .post(format!("{base}/v1/recordings"))
                .bearer_auth(&secret)
                .json(&json!({
                    "source": "upload",
                    "expected_size_bytes": wav.len(),
                    "policy": invalid
                }))
                .send()
                .await
                .unwrap(),
            client
                .post(format!("{base}/v1/conversations"))
                .bearer_auth(&secret)
                .json(&json!({"policy": invalid}))
                .send()
                .await
                .unwrap(),
            client
                .post(format!(
                    "{base}/v1/recordings/{recording_id}/transcriptions"
                ))
                .bearer_auth(&secret)
                .json(&json!({"policy": invalid}))
                .send()
                .await
                .unwrap(),
        ];
        for response in responses {
            assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
            let body = response.text().await.unwrap();
            assert!(
                !body.contains(secret_term),
                "error echoed patient data: {body}"
            );
        }
    }

    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}
