use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{ApiKeyId, AppId, AudioObject, AudioObjectId, ResourceOwner, TenantId};
use sap_server::agent::AgentService;
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, all_scopes, generate_api_key, hash_credential};
use sap_store::Store;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn setup() -> (Store, String, ResourceOwner, AudioObjectId, String) {
    setup_with_agent(None).await
}

async fn setup_with_agent(
    agent_url: Option<&str>,
) -> (Store, String, ResourceOwner, AudioObjectId, String) {
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let store = Store::connect_with_webhook_key(&url, Some([7; 32]))
        .await
        .unwrap();
    let mut db_lock = store.pool().acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock(424246)")
        .execute(&mut *db_lock)
        .await
        .unwrap();

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tenant = TenantId::new();
    store
        .create_tenant(tenant, &format!("idem-tenant-{suffix}"))
        .await
        .unwrap();
    let app = AppId::new();
    let principal = store
        .create_app(app, tenant, &format!("idem-app-{suffix}"))
        .await
        .unwrap();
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
    store.allow_destination(app, "local").await.unwrap();
    let owner = ResourceOwner {
        tenant_id: tenant,
        app_id: app,
    };
    let audio_id = AudioObjectId::new();
    store
        .create_audio(
            owner,
            &AudioObject {
                id: audio_id,
                destination: "local".into(),
                object_key: format!("audio/{suffix}"),
                media_type: "audio/wav".into(),
                size_bytes: 1,
            },
        )
        .await
        .unwrap();

    let root = std::env::temp_dir().join(format!("sap-idem-test-{suffix}"));
    let local = Arc::new(LocalAudioStore::new(&root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let router = api::router(api::AppState {
        filter_invented_text: true,
        speech_second_check: Default::default(),
        cluster: None,
        shutdown: Default::default(),
        store: store.clone(),
        auth: AuthService::new(store.clone(), AuthMode::Required),
        audio_stores: AudioStoreRegistry::new("local", stores).unwrap(),
        speaker_sources: Default::default(),
        embedder: None,
        live_transcriber: None,
        pipeline: None,
        tts: None,
        agent: agent_url.map(|url| {
            Arc::new(AgentService::new(
                url.to_owned(),
                "test-model".into(),
                None,
                "system".into(),
            ))
        }),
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
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (store, secret, owner, audio_id, format!("http://{address}"))
}

async fn post_job(
    client: &reqwest::Client,
    base: &str,
    secret: &str,
    key: Option<&str>,
    body: &Value,
) -> reqwest::Response {
    let mut request = client.post(format!("{base}/v1/jobs")).bearer_auth(secret);
    if let Some(key) = key {
        request = request.header("idempotency-key", key);
    }
    request.json(body).send().await.unwrap()
}

async fn post_with_key(
    client: &reqwest::Client,
    url: &str,
    secret: &str,
    key: Option<&str>,
) -> reqwest::Response {
    let mut request = client.post(url).bearer_auth(secret);
    if let Some(key) = key {
        request = request.header("idempotency-key", key);
    }
    request.send().await.unwrap()
}

#[tokio::test]
async fn job_creation_replays_one_result_and_rejects_key_reuse() {
    let (store, secret, owner, audio_id, base) = setup().await;
    let client = reqwest::Client::new();
    let body = json!({"audio_id": audio_id, "priority": 2});

    let first = post_job(&client, &base, &secret, Some("same-key"), &body).await;
    assert_eq!(first.status(), 200);
    let first_body: Value = first.json().await.unwrap();
    let replay = post_job(&client, &base, &secret, Some("same-key"), &body).await;
    assert_eq!(replay.status(), 200);
    assert_eq!(replay.json::<Value>().await.unwrap(), first_body);

    let mismatch = post_job(
        &client,
        &base,
        &secret,
        Some("same-key"),
        &json!({"audio_id": audio_id, "priority": 3}),
    )
    .await;
    assert_eq!(mismatch.status(), 409);

    let malformed = client
        .post(format!("{base}/v1/jobs"))
        .bearer_auth(&secret)
        .header("idempotency-key", "same-key")
        .header("content-type", "application/json")
        .body("{not-json")
        .send()
        .await
        .unwrap();
    assert_eq!(malformed.status(), 409);

    let no_key_a: Value = post_job(&client, &base, &secret, None, &body)
        .await
        .json()
        .await
        .unwrap();
    let no_key_b: Value = post_job(&client, &base, &secret, None, &body)
        .await
        .json()
        .await
        .unwrap();
    assert_ne!(no_key_a["id"], no_key_b["id"]);

    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE audio_id = $1 AND tenant_id = $2 AND app_id = $3",
    )
    .bind(audio_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(count, 3);

    sqlx::query(
        "UPDATE idempotency_records SET expires_at = now() - interval '1 second' \
         WHERE app_id = $1 AND operation = 'jobs.create' AND key = 'same-key'",
    )
    .bind(owner.app_id.0)
    .execute(store.pool())
    .await
    .unwrap();
    let after_expiry: Value = post_job(&client, &base, &secret, Some("same-key"), &body)
        .await
        .json()
        .await
        .unwrap();
    assert_ne!(after_expiry["id"], first_body["id"]);
}

#[tokio::test]
async fn session_and_speaker_creation_replay_the_original_resources() {
    let (store, secret, owner, _audio_id, base) = setup().await;
    let client = reqwest::Client::new();

    let create_session = |key: &'static str| {
        client
            .post(format!("{base}/v1/sessions"))
            .bearer_auth(&secret)
            .header("idempotency-key", key)
            .json(&json!({"destination": "local"}))
            .send()
    };
    let first = create_session("session-key").await.unwrap();
    assert_eq!(first.status(), 200);
    let first: Value = first.json().await.unwrap();
    let replay: Value = create_session("session-key")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay, first);

    let sessions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sessions WHERE tenant_id = $1 AND app_id = $2")
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
    let recordings: i64 =
        sqlx::query_scalar("SELECT count(*) FROM recordings WHERE tenant_id = $1 AND app_id = $2")
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!((sessions, recordings), (1, 1));

    let first: Value = client
        .post(format!("{base}/v1/speakers"))
        .bearer_auth(&secret)
        .header("idempotency-key", "speaker-key")
        .json(&json!({"external_id": "user-42", "display_name": "Ada"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let replay: Value = client
        .post(format!("{base}/v1/speakers"))
        .bearer_auth(&secret)
        .header("idempotency-key", "speaker-key")
        .json(&json!({"external_id": "user-42", "display_name": "Ada"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay, first);
    let conversation_body = json!({"destination": "local"});
    let conversation: Value = client
        .post(format!("{base}/v1/conversations"))
        .bearer_auth(&secret)
        .header("idempotency-key", "conversation-key")
        .json(&conversation_body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let conversation_replay: Value = client
        .post(format!("{base}/v1/conversations"))
        .bearer_auth(&secret)
        .header("idempotency-key", "conversation-key")
        .json(&conversation_body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(conversation_replay, conversation);
    let conversations: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM conversations WHERE tenant_id = $1 AND app_id = $2",
    )
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(conversations, 1);

    let conflict = client
        .post(format!("{base}/v1/speakers"))
        .bearer_auth(&secret)
        .header("idempotency-key", "speaker-key")
        .json(&json!({"external_id": "user-42", "display_name": "Grace"}))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), 409);
}

#[tokio::test]
async fn a_renewed_pending_claim_cannot_be_stolen_as_stale() {
    let (store, _secret, owner, _audio_id, _base) = setup().await;
    let token = uuid::Uuid::new_v4();
    let first = store
        .claim_idempotent(owner, "lease.test", "lease-key", b"request", token)
        .await
        .unwrap();
    assert_eq!(first, sap_store::IdempotentClaim::Claimed);

    sqlx::query(
        "UPDATE idempotency_records SET claim_expires_at = now() - interval '1 second' \
         WHERE app_id = $1 AND operation = 'lease.test' AND key = 'lease-key'",
    )
    .bind(owner.app_id.0)
    .execute(store.pool())
    .await
    .unwrap();
    assert!(
        store
            .renew_idempotent_claim(owner, "lease.test", "lease-key", token)
            .await
            .unwrap()
    );
    let second = store
        .claim_idempotent(
            owner,
            "lease.test",
            "lease-key",
            b"request",
            uuid::Uuid::new_v4(),
        )
        .await
        .unwrap();
    assert_eq!(second, sap_store::IdempotentClaim::Pending);

    sqlx::query(
        "UPDATE idempotency_records SET claim_expires_at = now() - interval '1 second' \
         WHERE app_id = $1 AND operation = 'lease.test' AND key = 'lease-key'",
    )
    .bind(owner.app_id.0)
    .execute(store.pool())
    .await
    .unwrap();
    let stolen = store
        .claim_idempotent(
            owner,
            "lease.test",
            "lease-key",
            b"request",
            uuid::Uuid::new_v4(),
        )
        .await
        .unwrap();
    assert_eq!(stolen, sap_store::IdempotentClaim::Claimed);
}

#[tokio::test]
async fn concurrent_requests_share_one_job_and_failures_do_not_claim_the_key() {
    let (store, secret, owner, audio_id, base) = setup().await;
    let client = reqwest::Client::new();
    let body = json!({"audio_id": audio_id});
    let (a, b) = tokio::join!(
        post_job(&client, &base, &secret, Some("race-key"), &body),
        post_job(&client, &base, &secret, Some("race-key"), &body),
    );
    assert_eq!(a.status(), 200);
    assert_eq!(b.status(), 200);
    assert_eq!(
        a.json::<Value>().await.unwrap(),
        b.json::<Value>().await.unwrap()
    );
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE audio_id = $1 AND tenant_id = $2 AND app_id = $3",
    )
    .bind(audio_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(count, 1);

    let missing = post_job(
        &client,
        &base,
        &secret,
        Some("retry-key"),
        &json!({"audio_id": AudioObjectId::new()}),
    )
    .await;
    assert_eq!(missing.status(), 404);
    let retry = post_job(&client, &base, &secret, Some("retry-key"), &body).await;
    assert_eq!(retry.status(), 200);
}

#[tokio::test]
async fn recording_and_grant_creation_replay_and_reject_key_reuse() {
    let (store, secret, owner, _audio_id, base) = setup().await;
    let client = reqwest::Client::new();
    let body = json!({
        "source": "upload",
        "media_type": "audio/wav",
        "expected_size_bytes": 4,
        "title": "first.wav",
        "grant": {"user_ref": "user-1"}
    });
    let create_recording = |key: Option<&'static str>, body: &Value| {
        let mut request = client
            .post(format!("{base}/v1/recordings"))
            .bearer_auth(&secret);
        if let Some(key) = key {
            request = request.header("idempotency-key", key);
        }
        request.json(body).send()
    };
    let first = create_recording(Some("recording-key"), &body)
        .await
        .unwrap();
    assert_eq!(first.status(), 200);
    let first: Value = first.json().await.unwrap();
    assert_eq!(first["source"], "upload");
    assert_eq!(first["status"], "uploading");
    assert_eq!(first["grant"]["user_ref"], "user-1");
    let fetched: Value = client
        .get(format!(
            "{base}/v1/recordings/{}",
            first["id"].as_str().unwrap()
        ))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut without_grant = first.clone();
    without_grant.as_object_mut().unwrap().remove("grant");
    assert_eq!(fetched, without_grant);
    let replay = create_recording(Some("recording-key"), &body)
        .await
        .unwrap();
    assert_eq!(replay.status(), 200);
    assert_eq!(replay.json::<Value>().await.unwrap(), first);
    let conflict = create_recording(
        Some("recording-key"),
        &json!({
            "source": "upload",
            "media_type": "audio/wav",
            "expected_size_bytes": 4,
            "title": "changed.wav",
            "grant": {"user_ref": "user-1"}
        }),
    )
    .await
    .unwrap();
    assert_eq!(conflict.status(), 409);
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT \
            (SELECT count(*) FROM sessions WHERE tenant_id = $1 AND app_id = $2), \
            (SELECT count(*) FROM recordings WHERE tenant_id = $1 AND app_id = $2), \
            (SELECT count(*) FROM resource_grants WHERE tenant_id = $1 AND app_id = $2)",
    )
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(counts, (1, 1, 1));

    let recording_id = first["id"].as_str().unwrap().to_owned();
    let grant_body = json!({"user_ref": "user-2"});
    let create_grant = |id: &str, key: &'static str, body: &Value| {
        client
            .post(format!("{base}/v1/recordings/{id}/grants"))
            .bearer_auth(&secret)
            .header("idempotency-key", key)
            .json(body)
            .send()
    };
    let first: Value = create_grant(&recording_id, "grant-key", &grant_body)
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let replay: Value = create_grant(&recording_id, "grant-key", &grant_body)
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay, first);
    let conflict = create_grant(&recording_id, "grant-key", &json!({"user_ref": "user-3"}))
        .await
        .unwrap();
    assert_eq!(conflict.status(), 409);
    let grants: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM resource_grants WHERE tenant_id = $1 AND app_id = $2",
    )
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(grants, 2);

    let second_recording: Value = client
        .post(format!("{base}/v1/recordings"))
        .bearer_auth(&secret)
        .json(&json!({"source": "live"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let second_id = second_recording["id"].as_str().unwrap();
    let cross_resource = create_grant(second_id, "grant-key", &grant_body)
        .await
        .unwrap();
    assert_eq!(cross_resource.status(), 409);
}

#[tokio::test]
async fn live_ticket_creation_replays_and_rejects_different_bytes() {
    let (store, secret, owner, _audio_id, base) = setup().await;
    let client = reqwest::Client::new();
    let created: Value = client
        .post(format!("{base}/v1/recordings"))
        .bearer_auth(&secret)
        .json(&json!({
            "source": "live",
            "grant": {"user_ref": "user-1"}
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let recording_id = created["id"].as_str().unwrap().to_owned();
    let grant = created["grant"]["token"].as_str().unwrap().to_owned();
    let body = json!({
        "resource_kind": "recording",
        "resource_id": recording_id,
        "operation": "stream"
    });
    let post = |raw: Option<String>| {
        let request = client
            .post(format!("{base}/v1/live-tickets"))
            .bearer_auth(&grant)
            .header("idempotency-key", "ticket-key");
        match raw {
            Some(raw) => request
                .header("content-type", "application/json")
                .body(raw)
                .send(),
            None => request.json(&body).send(),
        }
    };
    let first = post(None).await.unwrap();
    assert_eq!(first.status(), 200);
    let first: Value = first.json().await.unwrap();
    assert_eq!(first["expires_in_seconds"], 90);
    let replay = post(None).await.unwrap();
    assert_eq!(replay.status(), 200);
    assert_eq!(replay.json::<Value>().await.unwrap(), first);
    let conflict = post(Some(format!(
        "{{ \"resource_kind\": \"recording\", \"resource_id\": \"{recording_id}\", \"operation\": \"stream\" }}"
    )))
    .await
    .unwrap();
    assert_eq!(conflict.status(), 409);
    let tickets: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM live_tickets WHERE tenant_id = $1 AND app_id = $2",
    )
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(tickets, 1);
}

#[tokio::test]
async fn retranscribe_replays_and_creates_one_job_set() {
    let (store, secret, owner, audio_id, base) = setup().await;
    let client = reqwest::Client::new();
    let created: Value = client
        .post(format!("{base}/v1/recordings"))
        .bearer_auth(&secret)
        .json(&json!({"source": "live"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let recording_id = created["id"].as_str().unwrap().to_owned();
    let session_id: uuid::Uuid = created["session_id"].as_str().unwrap().parse().unwrap();
    let source_job = uuid::Uuid::new_v4();
    sqlx::query("UPDATE sessions SET status = 'closed', closed_at = now() WHERE id = $1")
        .bind(session_id)
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO jobs (id, audio_id, status, tenant_id, app_id) \
         VALUES ($1, $2, 'succeeded', $3, $4)",
    )
    .bind(source_job)
    .bind(audio_id.0)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO session_jobs \
         (session_id, stream_id, channel_index, job_id, tenant_id, app_id) \
         VALUES ($1, 0, 0, $2, $3, $4)",
    )
    .bind(session_id)
    .bind(source_job)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .execute(store.pool())
    .await
    .unwrap();

    let post = |body: &Value| {
        client
            .post(format!(
                "{base}/v1/recordings/{recording_id}/transcriptions"
            ))
            .bearer_auth(&secret)
            .header("idempotency-key", "retranscribe-key")
            .json(body)
            .send()
    };
    let body = json!({"policy": {"priority": 1}});
    let first = post(&body).await.unwrap();
    assert_eq!(first.status(), 200);
    let first: Value = first.json().await.unwrap();
    assert_eq!(first["job_ids"].as_array().unwrap().len(), 1);
    let replay = post(&body).await.unwrap();
    assert_eq!(replay.status(), 200);
    assert_eq!(replay.json::<Value>().await.unwrap(), first);
    let conflict = post(&json!({"policy": {"priority": 2}})).await.unwrap();
    assert_eq!(conflict.status(), 409);
    let jobs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE session_id = $1 AND tenant_id = $2 AND app_id = $3",
    )
    .bind(session_id)
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(jobs, 1);
}

#[tokio::test]
async fn conversation_turn_replays_conflicts_and_answers_once() {
    let llm = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(150))
                .set_body_json(json!({
                    "choices": [{"message": {"content": "Hi there"}}]
                })),
        )
        .expect(2)
        .mount(&llm)
        .await;
    let (store, secret, owner, _audio_id, base) = setup_with_agent(Some(&llm.uri())).await;
    let client = reqwest::Client::new();
    let conversation: Value = client
        .post(format!("{base}/v1/conversations"))
        .bearer_auth(&secret)
        .json(&json!({"destination": "local"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let conversation_id = conversation["id"].as_str().unwrap().to_owned();
    let post = |key: &'static str, text: &str| {
        client
            .post(format!("{base}/v1/conversations/{conversation_id}/turns"))
            .bearer_auth(&secret)
            .header("idempotency-key", key)
            .json(&json!({"text": text}))
            .send()
    };
    let first = post("turn-key", "Hello").await.unwrap();
    assert_eq!(first.status(), 200);
    let first: Value = first.json().await.unwrap();
    assert_eq!(first["reply"], "Hi there");
    let replay = post("turn-key", "Hello").await.unwrap();
    assert_eq!(replay.status(), 200);
    assert_eq!(replay.json::<Value>().await.unwrap(), first);
    let conflict = post("turn-key", "Different").await.unwrap();
    assert_eq!(conflict.status(), 409);
    let (a, b) = tokio::join!(
        post("turn-race-key", "Concurrent"),
        post("turn-race-key", "Concurrent"),
    );
    let a = a.unwrap();
    let b = b.unwrap();
    assert_eq!(a.status(), 200);
    assert_eq!(b.status(), 200);
    assert_eq!(
        a.json::<Value>().await.unwrap(),
        b.json::<Value>().await.unwrap()
    );
    let turns: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM conversation_turns WHERE tenant_id = $1 AND app_id = $2",
    )
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(turns, 2);
    let requests = llm.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);

    let stopped = client
        .post(format!("{base}/v1/conversations/{conversation_id}/stop"))
        .bearer_auth(&secret)
        .send()
        .await
        .unwrap();
    assert_eq!(stopped.status(), 204);
    let replay_after_stop = post("turn-key", "Hello").await.unwrap();
    assert_eq!(replay_after_stop.status(), 200);
    assert_eq!(replay_after_stop.json::<Value>().await.unwrap(), first);
    assert_eq!(llm.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn webhook_verify_and_rotation_replay_and_conflict_by_path() {
    let (store, secret, _owner, _audio_id, base) = setup().await;
    let client = reqwest::Client::new();
    let first: Value = client
        .post(format!("{base}/v1/webhook-endpoints"))
        .bearer_auth(&secret)
        .json(&json!({
            "url": "https://example.com/first",
            "event_types": ["job.created"]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let second: Value = client
        .post(format!("{base}/v1/webhook-endpoints"))
        .bearer_auth(&secret)
        .json(&json!({
            "url": "https://example.com/second",
            "event_types": ["job.created"]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let first_id = first["id"].as_str().unwrap();
    let second_id = second["id"].as_str().unwrap();

    let verify_url = format!("{base}/v1/webhook-endpoints/{first_id}/verify");
    let first_verify = post_with_key(&client, &verify_url, &secret, Some("verify-key")).await;
    assert_eq!(first_verify.status(), 202);
    let first_verify_body: Value = first_verify.json().await.unwrap();
    assert!(
        first_verify_body["dns_challenge"]["value"]
            .as_str()
            .unwrap()
            .starts_with("sap-verify-")
    );
    let replay = post_with_key(&client, &verify_url, &secret, Some("verify-key")).await;
    assert_eq!(replay.status(), 202);
    assert_eq!(replay.json::<Value>().await.unwrap(), first_verify_body);

    let conflict = post_with_key(
        &client,
        &format!("{base}/v1/webhook-endpoints/{second_id}/verify"),
        &secret,
        Some("verify-key"),
    )
    .await;
    assert_eq!(conflict.status(), 409);
    let second_challenges: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM webhook_endpoint_challenges WHERE endpoint_id = $1",
    )
    .bind(uuid::Uuid::parse_str(second_id).unwrap())
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(second_challenges, 0);

    let rotate_url = format!("{base}/v1/webhook-endpoints/{first_id}/rotate-secret");
    let first_rotate = post_with_key(&client, &rotate_url, &secret, Some("rotate-key")).await;
    assert_eq!(first_rotate.status(), 200);
    let first_rotate_body: Value = first_rotate.json().await.unwrap();
    assert!(
        first_rotate_body["secret"]
            .as_str()
            .unwrap()
            .starts_with("sapwhsec_")
    );
    let replay = post_with_key(&client, &rotate_url, &secret, Some("rotate-key")).await;
    assert_eq!(replay.status(), 200);
    assert_eq!(replay.json::<Value>().await.unwrap(), first_rotate_body);
    let secret_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM webhook_secrets WHERE endpoint_id = $1")
            .bind(uuid::Uuid::parse_str(first_id).unwrap())
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(secret_count, 2);

    let conflict = post_with_key(
        &client,
        &format!("{base}/v1/webhook-endpoints/{second_id}/rotate-secret"),
        &secret,
        Some("rotate-key"),
    )
    .await;
    assert_eq!(conflict.status(), 409);
    let second_secrets: i64 =
        sqlx::query_scalar("SELECT count(*) FROM webhook_secrets WHERE endpoint_id = $1")
            .bind(uuid::Uuid::parse_str(second_id).unwrap())
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(second_secrets, 1);
}

#[tokio::test]
async fn webhook_redelivery_replays_and_conflicts_without_extra_deliveries() {
    let (store, secret, _owner, audio_id, base) = setup().await;
    let client = reqwest::Client::new();
    let endpoint: Value = client
        .post(format!("{base}/v1/webhook-endpoints"))
        .bearer_auth(&secret)
        .json(&json!({
            "url": "https://example.com/redeliver",
            "event_types": ["job.created"]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let endpoint_id = uuid::Uuid::parse_str(endpoint["id"].as_str().unwrap()).unwrap();
    sqlx::query("UPDATE webhook_endpoints SET status = 'active' WHERE id = $1")
        .bind(endpoint_id)
        .execute(store.pool())
        .await
        .unwrap();

    for _ in 0..2 {
        let job = post_job(
            &client,
            &base,
            &secret,
            None,
            &json!({"audio_id": audio_id}),
        )
        .await;
        assert_eq!(job.status(), 200);
    }
    let deliveries: Vec<(uuid::Uuid, uuid::Uuid)> = sqlx::query_as(
        "SELECT id, event_id FROM webhook_deliveries \
         WHERE endpoint_id = $1 ORDER BY created_at, event_id, id LIMIT 2",
    )
    .bind(endpoint_id)
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(deliveries.len(), 2);
    let (delivery_id, event_id) = deliveries[0];
    let (other_delivery_id, other_event_id) = deliveries[1];

    let redeliver_url = format!("{base}/v1/webhook-deliveries/{delivery_id}/redeliver");
    let first = post_with_key(&client, &redeliver_url, &secret, Some("redeliver-key")).await;
    assert_eq!(first.status(), 202);
    let first_body: Value = first.json().await.unwrap();
    assert_ne!(first_body["id"], json!(delivery_id.to_string()));
    let replay = post_with_key(&client, &redeliver_url, &secret, Some("redeliver-key")).await;
    assert_eq!(replay.status(), 202);
    assert_eq!(replay.json::<Value>().await.unwrap(), first_body);
    let event_deliveries: i64 =
        sqlx::query_scalar("SELECT count(*) FROM webhook_deliveries WHERE event_id = $1")
            .bind(event_id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(event_deliveries, 2);

    let conflict = post_with_key(
        &client,
        &format!("{base}/v1/webhook-deliveries/{other_delivery_id}/redeliver"),
        &secret,
        Some("redeliver-key"),
    )
    .await;
    assert_eq!(conflict.status(), 409);
    let other_event_deliveries: i64 =
        sqlx::query_scalar("SELECT count(*) FROM webhook_deliveries WHERE event_id = $1")
            .bind(other_event_id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(other_event_deliveries, 1);
}

#[tokio::test]
async fn conversation_stop_replays_and_conflicts_by_path() {
    let (store, secret, _owner, _audio_id, base) = setup().await;
    let client = reqwest::Client::new();
    let first: Value = client
        .post(format!("{base}/v1/conversations"))
        .bearer_auth(&secret)
        .json(&json!({"destination": "local"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let second: Value = client
        .post(format!("{base}/v1/conversations"))
        .bearer_auth(&secret)
        .json(&json!({"destination": "local"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let first_id = first["id"].as_str().unwrap().to_owned();
    let second_id = second["id"].as_str().unwrap().to_owned();

    let stop_url = format!("{base}/v1/conversations/{first_id}/stop");
    let first_stop = post_with_key(&client, &stop_url, &secret, Some("stop-key")).await;
    assert_eq!(first_stop.status(), 204);
    assert!(first_stop.bytes().await.unwrap().is_empty());
    let replay = post_with_key(&client, &stop_url, &secret, Some("stop-key")).await;
    assert_eq!(replay.status(), 204);
    assert!(replay.bytes().await.unwrap().is_empty());
    let first_state: String = sqlx::query_scalar("SELECT state FROM conversations WHERE id = $1")
        .bind(uuid::Uuid::parse_str(&first_id).unwrap())
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(first_state, "stopped");

    let conflict = post_with_key(
        &client,
        &format!("{base}/v1/conversations/{second_id}/stop"),
        &secret,
        Some("stop-key"),
    )
    .await;
    assert_eq!(conflict.status(), 409);
    let second_state: String = sqlx::query_scalar("SELECT state FROM conversations WHERE id = $1")
        .bind(uuid::Uuid::parse_str(&second_id).unwrap())
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(second_state, "active");
}

#[tokio::test]
async fn idempotent_mutations_reserve_quota_once_and_link_grants_on_replay() {
    let (store, secret, owner, audio_id, base) = setup().await;
    let client = reqwest::Client::new();
    let tenant = owner.tenant_id;
    let app = owner.app_id;

    store
        .set_quota_policy(
            tenant,
            "tenant",
            &tenant.to_string(),
            "concurrent_live_sessions",
            1,
        )
        .await
        .unwrap();
    let create_session = || {
        client
            .post(format!("{base}/v1/sessions"))
            .bearer_auth(&secret)
            .header("idempotency-key", "quota-session-key")
            .json(&json!({"destination": "local"}))
            .send()
    };
    let first = create_session().await.unwrap();
    assert_eq!(first.status(), 200);
    let first: Value = first.json().await.unwrap();
    let replay = create_session().await.unwrap();
    assert_eq!(replay.status(), 200);
    assert_eq!(replay.json::<Value>().await.unwrap(), first);
    let recording_id = first["recording_id"].as_str().unwrap();
    assert_eq!(
        client
            .delete(format!("{base}/v1/recordings/{recording_id}"))
            .bearer_auth(&secret)
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::NO_CONTENT
    );

    store
        .set_quota_policy(
            tenant,
            "user",
            &format!("{app}:u-idem"),
            "concurrent_live_sessions",
            1,
        )
        .await
        .unwrap();
    let conversation_body = json!({
        "destination": "local",
        "grant": {"user_ref": "u-idem"},
    });
    let create_conversation = || {
        client
            .post(format!("{base}/v1/conversations"))
            .bearer_auth(&secret)
            .header("idempotency-key", "quota-conversation-key")
            .json(&conversation_body)
            .send()
    };
    let first = create_conversation().await.unwrap();
    assert_eq!(first.status(), 200);
    let first: Value = first.json().await.unwrap();
    let replay = create_conversation().await.unwrap();
    assert_eq!(replay.status(), 200);
    assert_eq!(replay.json::<Value>().await.unwrap(), first);
    let (grant_count, session_user_ref): (i64, Option<String>) = tokio::join!(
        async {
            sqlx::query_scalar(
                "SELECT count(*) FROM resource_grants WHERE tenant_id = $1 AND app_id = $2",
            )
            .bind(tenant.0)
            .bind(app.0)
            .fetch_one(store.pool())
            .await
            .unwrap()
        },
        async {
            sqlx::query_scalar("SELECT user_ref FROM sessions WHERE id = $1")
                .bind(
                    first["session_id"]
                        .as_str()
                        .unwrap()
                        .parse::<uuid::Uuid>()
                        .unwrap(),
                )
                .fetch_one(store.pool())
                .await
                .unwrap()
        }
    );
    assert_eq!(grant_count, 1);
    assert_eq!(session_user_ref.as_deref(), Some("u-idem"));

    let conversation_id = first["id"].as_str().unwrap();
    let stop_url = format!("{base}/v1/conversations/{conversation_id}/stop");
    let stop = || {
        client
            .post(&stop_url)
            .bearer_auth(&secret)
            .header("idempotency-key", "quota-stop-key")
            .send()
    };
    assert_eq!(stop().await.unwrap().status(), 204);
    assert_eq!(stop().await.unwrap().status(), 204);
    let state: String = sqlx::query_scalar("SELECT state FROM conversations WHERE id = $1")
        .bind(conversation_id.parse::<uuid::Uuid>().unwrap())
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(state, "stopped");
    let next = client
        .post(format!("{base}/v1/conversations"))
        .bearer_auth(&secret)
        .header("idempotency-key", "quota-conversation-next")
        .json(&conversation_body)
        .send()
        .await
        .unwrap();
    assert_eq!(next.status(), 200);

    let job_body = json!({"audio_id": audio_id});
    let create_job = || {
        client
            .post(format!("{base}/v1/jobs"))
            .bearer_auth(&secret)
            .header("idempotency-key", "quota-job-key")
            .json(&job_body)
            .send()
    };
    let first = create_job().await.unwrap();
    assert_eq!(first.status(), 200);
    let first: Value = first.json().await.unwrap();
    let replay = create_job().await.unwrap();
    assert_eq!(replay.status(), 200);
    assert_eq!(replay.json::<Value>().await.unwrap(), first);
    let job_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM jobs WHERE tenant_id = $1 AND app_id = $2")
            .bind(tenant.0)
            .bind(app.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(job_count, 1);

    let recording: Value = client
        .post(format!("{base}/v1/recordings"))
        .bearer_auth(&secret)
        .json(&json!({
            "source": "upload",
            "destination": "local",
            "expected_size_bytes": 4,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let recording_id = recording["id"].as_str().unwrap();
    let ticket_body = json!({
        "resource_kind": "recording",
        "resource_id": recording_id,
        "operation": "stream",
    });
    let create_ticket = || {
        client
            .post(format!("{base}/v1/live-tickets"))
            .bearer_auth(&secret)
            .header("idempotency-key", "quota-ticket-key")
            .json(&ticket_body)
            .send()
    };
    let first = create_ticket().await.unwrap();
    assert_eq!(first.status(), 200);
    let first: Value = first.json().await.unwrap();
    let replay = create_ticket().await.unwrap();
    assert_eq!(replay.status(), 200);
    assert_eq!(replay.json::<Value>().await.unwrap(), first);
    let ticket_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM live_tickets WHERE tenant_id = $1 AND app_id = $2",
    )
    .bind(tenant.0)
    .bind(app.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(ticket_count, 1);
}

#[tokio::test]
async fn confidential_idempotent_responses_are_encrypted_at_rest_and_replayed() {
    let (store, secret, owner, _audio_id, base) = setup().await;
    let client = reqwest::Client::new();
    let endpoint_body = json!({
        "url": "https://example.com/encrypted",
        "event_types": ["job.created"]
    });
    let created: Value = client
        .post(format!("{base}/v1/webhook-endpoints"))
        .bearer_auth(&secret)
        .header("idempotency-key", "encrypted-hook")
        .json(&endpoint_body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let secret_value = created["secret"].as_str().unwrap();
    let stored: Vec<u8> = sqlx::query_scalar(
        "SELECT response_body FROM idempotency_records \
         WHERE app_id = $1 AND operation = 'webhooks.create_endpoint' AND key = 'encrypted-hook'",
    )
    .bind(owner.app_id.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(stored.starts_with(b"sap-idem-v1:"));
    assert!(
        !stored
            .windows(secret_value.len())
            .any(|window| window == secret_value.as_bytes()),
        "stored idempotency response must not contain the plaintext secret"
    );
    let replay: Value = client
        .post(format!("{base}/v1/webhook-endpoints"))
        .bearer_auth(&secret)
        .header("idempotency-key", "encrypted-hook")
        .json(&endpoint_body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay, created);

    let speaker: Value = client
        .post(format!("{base}/v1/speakers"))
        .bearer_auth(&secret)
        .json(&json!({"external_id": uuid::Uuid::new_v4().to_string()}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let speaker_id = speaker["id"].as_str().unwrap();
    let grant_body = json!({"user_ref": "encrypted-user"});
    let grant: Value = client
        .post(format!("{base}/v1/speakers/{speaker_id}/grants"))
        .bearer_auth(&secret)
        .header("idempotency-key", "encrypted-grant")
        .json(&grant_body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = grant["token"].as_str().unwrap();
    let stored: Vec<u8> = sqlx::query_scalar(
        "SELECT response_body FROM idempotency_records \
         WHERE app_id = $1 AND operation = 'speakers.grants.create' AND key = 'encrypted-grant'",
    )
    .bind(owner.app_id.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(stored.starts_with(b"sap-idem-v1:"));
    assert!(
        !stored
            .windows(token.len())
            .any(|window| window == token.as_bytes()),
        "stored idempotency response must not contain the plaintext token"
    );
    let replay: Value = client
        .post(format!("{base}/v1/speakers/{speaker_id}/grants"))
        .bearer_auth(&secret)
        .header("idempotency-key", "encrypted-grant")
        .json(&grant_body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay, grant);
}

#[tokio::test]
async fn confidential_idempotency_requires_a_key_and_rolls_back() {
    let (_keyed_store, _secret, owner, _audio_id, _base) = setup().await;
    let url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let unkeyed = Store::connect_with_webhook_key(&url, None).await.unwrap();
    let result = unkeyed
        .idempotent(owner, "confidential.test", "no-key", b"body", |_| {
            Box::pin(async { Ok((200, br#"{"token":"secret"}"#.to_vec())) })
        })
        .await;
    assert!(matches!(
        result,
        Err(sap_store::StoreError::Configuration(_))
    ));
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM idempotency_records WHERE app_id = $1 AND key = 'no-key'",
    )
    .bind(owner.app_id.0)
    .fetch_one(unkeyed.pool())
    .await
    .unwrap();
    assert_eq!(count, 0);

    let called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let first = unkeyed
        .idempotent(owner, "public.test", "public-key", b"body", |_| {
            Box::pin(async { Ok((200, br#"{"ok":true}"#.to_vec())) })
        })
        .await
        .unwrap();
    assert_eq!(first.body, br#"{"ok":true}"#);
    let called_flag = called.clone();
    let replay = unkeyed
        .idempotent(owner, "public.test", "public-key", b"body", move |_| {
            Box::pin(async move {
                called_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok((200, Vec::new()))
            })
        })
        .await
        .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.body, br#"{"ok":true}"#);
    assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
}

#[tokio::test]
async fn malformed_and_invalid_different_inputs_conflict_with_existing_key() {
    let (_store, secret, _owner, _audio_id, base) = setup().await;
    let client = reqwest::Client::new();
    let created = client
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(&secret)
        .header("idempotency-key", "session-conflict")
        .json(&json!({"destination": "local"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 200);
    let malformed = client
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(&secret)
        .header("idempotency-key", "session-conflict")
        .header("content-type", "application/json")
        .body("{")
        .send()
        .await
        .unwrap();
    assert_eq!(malformed.status(), 409);
    let semantically_invalid = client
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(&secret)
        .header("idempotency-key", "session-conflict")
        .json(&json!({"destination": "missing-destination"}))
        .send()
        .await
        .unwrap();
    assert_eq!(semantically_invalid.status(), 409);
}

#[tokio::test]
async fn newer_grant_and_tts_routes_are_idempotent() {
    let (store, secret, owner, _audio_id, base) = setup().await;
    let client = reqwest::Client::new();

    let speaker: Value = client
        .post(format!("{base}/v1/speakers"))
        .bearer_auth(&secret)
        .json(&json!({"external_id": uuid::Uuid::new_v4().to_string()}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let speaker_id = speaker["id"].as_str().unwrap();
    let grant_body = json!({"user_ref": "user-grant"});
    let speaker_grant = |key: &str| {
        client
            .post(format!("{base}/v1/speakers/{speaker_id}/grants"))
            .bearer_auth(&secret)
            .header("idempotency-key", key)
            .json(&grant_body)
            .send()
    };
    let first: Value = speaker_grant("speaker-grant-key")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let replay: Value = speaker_grant("speaker-grant-key")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay, first);
    let grants: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM resource_grants WHERE tenant_id = $1 AND app_id = $2",
    )
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(grants, 1);

    let tts_body = json!({"grant": {"user_ref": "tts-user"}});
    let create_tts = || {
        client
            .post(format!("{base}/v1/tts/requests"))
            .bearer_auth(&secret)
            .header("idempotency-key", "tts-create-key")
            .json(&tts_body)
            .send()
    };
    let first: Value = create_tts()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let replay: Value = create_tts()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay, first);
    let tts_id = first["id"].as_str().unwrap();
    let tts_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tts_requests WHERE tenant_id = $1 AND app_id = $2",
    )
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(tts_count, 1);
    let tts_grant = |key: &str| {
        client
            .post(format!("{base}/v1/tts/requests/{tts_id}/grants"))
            .bearer_auth(&secret)
            .header("idempotency-key", key)
            .json(&json!({"user_ref": "tts-delegate"}))
            .send()
    };
    let first: Value = tts_grant("tts-grant-key")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let replay: Value = tts_grant("tts-grant-key")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay, first);

    let conversation: Value = client
        .post(format!("{base}/v1/conversations"))
        .bearer_auth(&secret)
        .json(&json!({"destination": "local"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let conversation_id = conversation["id"].as_str().unwrap();
    let conv_grant = |key: &str| {
        client
            .post(format!("{base}/v1/conversations/{conversation_id}/grants"))
            .bearer_auth(&secret)
            .header("idempotency-key", key)
            .json(&json!({"user_ref": "conv-delegate"}))
            .send()
    };
    let first: Value = conv_grant("conv-grant-key")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let replay: Value = conv_grant("conv-grant-key")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay, first);
    let grant_id = first["id"].as_str().unwrap();
    let revoke = |key: &str| {
        client
            .delete(format!("{base}/v1/grants/{grant_id}"))
            .bearer_auth(&secret)
            .header("idempotency-key", key)
            .send()
    };
    let first: Value = revoke("revoke-key").await.unwrap().json().await.unwrap();
    assert_eq!(first["revoked"], true);
    let replay: Value = revoke("revoke-key").await.unwrap().json().await.unwrap();
    assert_eq!(replay, first);
}

#[tokio::test]
async fn idempotency_prune_removes_expired_and_stale_pending_records() {
    let (store, _secret, owner, _audio_id, _base) = setup().await;
    for key in ["expired", "active"] {
        store
            .idempotent(owner, "prune.test", key, b"body", |_| {
                Box::pin(async { Ok((200, b"{}".to_vec())) })
            })
            .await
            .unwrap();
    }
    let token = uuid::Uuid::new_v4();
    store
        .claim_idempotent(owner, "prune.test", "stale-pending", b"body", token)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE idempotency_records SET expires_at = now() - interval '1 second' \
         WHERE app_id = $1 AND operation = 'prune.test' AND key = 'expired'",
    )
    .bind(owner.app_id.0)
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE idempotency_records SET claim_expires_at = now() - interval '1 second' \
         WHERE app_id = $1 AND operation = 'prune.test' AND key = 'stale-pending'",
    )
    .bind(owner.app_id.0)
    .execute(store.pool())
    .await
    .unwrap();
    let removed = store.prune_expired_idempotency().await.unwrap();
    assert_eq!(removed, 2);
    let remaining: Vec<String> = sqlx::query_scalar(
        "SELECT key FROM idempotency_records WHERE app_id = $1 AND operation = 'prune.test'",
    )
    .bind(owner.app_id.0)
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(remaining, vec!["active".to_owned()]);
}
