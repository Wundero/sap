use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{
    ApiKeyId, AppId, AudioObject, AudioObjectId, DraftMode, ResourceOwner, TenantId, WorkKind,
};
use sap_processing::{AudioInput, Embedder, TranscribeError, TranscribePolicy, Transcriber};
use sap_server::agent::AgentService;
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, all_scopes, generate_api_key, hash_credential};
use sap_server::models::ModelStore;
use sap_server::tts::TtsService;
use sap_store::Store;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn auth_message(ticket: &str) -> Message {
    Message::text(json!({"type": "authenticate", "ticket": ticket}).to_string())
}

struct FakeEmbedder;

#[async_trait]
impl Embedder for FakeEmbedder {
    async fn embed(&self, audio: AudioInput<'_>) -> Result<Vec<f32>, TranscribeError> {
        Ok(vec![audio.bytes.len() as f32, 0.5, 0.25])
    }
}

struct FakeLive;

#[async_trait]
impl Transcriber for FakeLive {
    async fn transcribe(
        &self,
        _audio: AudioInput<'_>,
        _policy: &TranscribePolicy,
    ) -> Result<sap_domain::Transcript, TranscribeError> {
        Ok(sap_domain::Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            language_evidence: None,
            status: sap_domain::TranscriptStatus::Final,
            language: Some("en".into()),
            utterances: vec![sap_domain::Utterance {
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

fn database_url() -> String {
    std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into())
}

fn all_scopes_vec() -> Vec<String> {
    all_scopes().into_iter().collect()
}

async fn fresh_owner(store: &Store, label: &str) -> (TenantId, AppId, ResourceOwner) {
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let tenant = TenantId::new();
    store
        .create_tenant(tenant, &format!("{label}-tenant-{suffix}"))
        .await
        .unwrap();
    let app = AppId::new();
    store
        .create_app(app, tenant, &format!("{label}-app-{suffix}"))
        .await
        .unwrap();
    store.allow_destination(app, "local").await.unwrap();
    (
        tenant,
        app,
        ResourceOwner {
            tenant_id: tenant,
            app_id: app,
        },
    )
}

async fn issue_key(store: &Store, app: AppId, scopes: &[String]) -> String {
    let principal = store.app_principal(app).await.unwrap().unwrap();
    let secret = generate_api_key("sapk_");
    store
        .create_api_key(
            ApiKeyId::new(),
            principal,
            &hash_credential(&secret),
            "member",
            scopes,
            None,
        )
        .await
        .unwrap();
    secret
}

fn state_with(
    store: &Store,
    root: &Path,
    customize: impl FnOnce(&mut api::AppState),
) -> api::AppState {
    let local = Arc::new(LocalAudioStore::new(root));
    let stores: HashMap<String, Arc<dyn AudioStore>> =
        HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
    let mut state = api::AppState {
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
        agent: None,
        acoustic_wake: None,
        models: None,
        compliance: Default::default(),
        scheduling: Default::default(),
        audit: Default::default(),
        settings: Default::default(),
        email: None,
    };
    customize(&mut state);
    state
}

async fn spawn(state: api::AppState) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server =
        tokio::spawn(async move { axum::serve(listener, api::router(state)).await.unwrap() });
    (format!("http://{address}"), server)
}

async fn ws_connect_with_bearer(
    url: &str,
    token: &str,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    Box<tokio_tungstenite::tungstenite::Error>,
> {
    let mut request =
        tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(url)
            .unwrap();
    request
        .headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    tokio_tungstenite::connect_async(request)
        .await
        .map(|(socket, _)| socket)
        .map_err(Box::new)
}

async fn quota_used(
    store: &Store,
    tenant: TenantId,
    app: AppId,
    user_ref: &str,
    dimension: &str,
) -> i64 {
    sqlx::query_scalar(
        "SELECT COALESCE(SUM(used), 0)::bigint FROM quota_usage \
         WHERE tenant_id = $1 AND scope_kind = 'user' AND scope_id = $2 AND dimension = $3",
    )
    .bind(tenant.0)
    .bind(format!("{app}:{user_ref}"))
    .bind(dimension)
    .fetch_one(store.pool())
    .await
    .unwrap()
}

async fn quota_used_scope(
    store: &Store,
    tenant: TenantId,
    scope_kind: &str,
    scope_id: &str,
    dimension: &str,
) -> i64 {
    sqlx::query_scalar(
        "SELECT COALESCE(SUM(used), 0)::bigint FROM quota_usage \
         WHERE tenant_id = $1 AND scope_kind = $2 AND scope_id = $3 AND dimension = $4",
    )
    .bind(tenant.0)
    .bind(scope_kind)
    .bind(scope_id)
    .bind(dimension)
    .fetch_one(store.pool())
    .await
    .unwrap()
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
fn files_under(path: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| {
            if entry.path().is_dir() {
                files_under(&entry.path())
            } else {
                1
            }
        })
        .sum()
}

#[tokio::test]
async fn stored_bytes_counts_chunks_user_policies_and_assembly_atomically() {
    let store = Store::connect(&database_url()).await.unwrap();
    let (tenant, app, owner) = fresh_owner(&store, "stored").await;
    store
        .set_quota_policy(tenant, "tenant", &tenant.to_string(), "stored_bytes", 6)
        .await
        .unwrap();
    store
        .set_quota_policy(tenant, "user", &format!("{app}:u1"), "stored_bytes", 4)
        .await
        .unwrap();
    let session = store
        .create_session(owner, "local", DraftMode::Server, "audio/wav", json!({}))
        .await
        .unwrap();
    store
        .set_session_user_ref(owner, session, "u1")
        .await
        .unwrap();
    store
        .add_session_chunk(owner, session, 0, 0, 0, "chunk-a", 3)
        .await
        .unwrap();
    assert_eq!(
        quota_used_scope(
            &store,
            tenant,
            "tenant",
            &tenant.to_string(),
            "stored_bytes"
        )
        .await,
        3
    );
    assert_eq!(
        quota_used(&store, tenant, app, "u1", "stored_bytes").await,
        3
    );
    let error = store
        .add_session_chunk(owner, session, 0, 0, 1, "chunk-b", 2)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("quota_exceeded:stored_bytes"));
    store
        .add_session_chunk(owner, session, 0, 0, 1, "chunk-b", 1)
        .await
        .unwrap();
    assert_eq!(
        quota_used(&store, tenant, app, "u1", "stored_bytes").await,
        4
    );
    let _job = store.close_session(owner, session).await.unwrap()[0];
    let claim = store
        .claim(
            "worker",
            &[WorkKind::AssembleSession],
            Duration::from_secs(30),
        )
        .await
        .unwrap()
        .unwrap();
    store
        .complete_assembly(
            &claim,
            &AudioObject {
                id: AudioObjectId::new(),
                destination: "local".into(),
                object_key: format!("assembled-final-{}", uuid::Uuid::new_v4()),
                media_type: "audio/wav".into(),
                size_bytes: 4,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        quota_used_scope(
            &store,
            tenant,
            "tenant",
            &tenant.to_string(),
            "stored_bytes"
        )
        .await,
        4
    );
    assert_eq!(
        quota_used(&store, tenant, app, "u1", "stored_bytes").await,
        4
    );

    let session2 = store
        .create_session(owner, "local", DraftMode::Server, "audio/wav", json!({}))
        .await
        .unwrap();
    store
        .add_session_chunk(owner, session2, 0, 0, 0, "chunk-c", 1)
        .await
        .unwrap();
    let error = store
        .set_session_user_ref(owner, session2, "u1")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("quota_exceeded:stored_bytes"));
    let assigned: Option<String> =
        sqlx::query_scalar("SELECT user_ref FROM sessions WHERE id = $1")
            .bind(session2.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert!(assigned.is_none());
    assert_eq!(
        quota_used(&store, tenant, app, "u1", "stored_bytes").await,
        4
    );
}

#[tokio::test]
async fn conversation_llm_and_tts_quotas_reserve_before_work_and_settle_actual() {
    let store = Store::connect(&database_url()).await.unwrap();
    let (tenant, app, _owner) = fresh_owner(&store, "conv-quota").await;
    let key = issue_key(&store, app, &all_scopes_vec()).await;
    let root = std::env::temp_dir().join(format!("sap-conv-quota-{}", uuid::Uuid::new_v4()));
    let llm = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{"message": {"content": "Hi there"}}]
        })))
        .mount(&llm)
        .await;
    let tts = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/audio/speech"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"reply-audio".to_vec()))
        .mount(&tts)
        .await;
    let state = state_with(&store, &root, |state| {
        state.agent = Some(Arc::new(AgentService::new(
            llm.uri(),
            "test".into(),
            None,
            "system".into(),
        )));
        state.tts = Some(Arc::new(TtsService::new(
            Some(tts.uri()),
            None,
            "default".into(),
        )));
    });
    let (base, server) = spawn(state).await;
    let client = reqwest::Client::new();

    store
        .set_quota_policy(tenant, "user", &format!("{app}:u1"), "llm_tokens_month", 0)
        .await
        .unwrap();
    store
        .set_quota_policy(
            tenant,
            "user",
            &format!("{app}:u1"),
            "tts_characters_month",
            2,
        )
        .await
        .unwrap();

    let conversation: Value = client
        .post(format!("{base}/v1/conversations"))
        .bearer_auth(&key)
        .json(&json!({
            "destination": "local",
            "voice": "v1",
            "language": "en",
            "grant": {"user_ref": "u1"}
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
    let grant_token = conversation["grant"]["token"].as_str().unwrap();

    let denied_llm = client
        .post(format!("{base}/v1/conversations/{id}/turns"))
        .bearer_auth(grant_token)
        .json(&json!({"text": "Hello"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied_llm.status(), reqwest::StatusCode::FORBIDDEN);
    let body: Value = denied_llm.json().await.unwrap();
    assert_eq!(body["dimension"], "llm_tokens_month");
    assert_eq!(llm.received_requests().await.unwrap().len(), 0);

    store
        .set_quota_policy(
            tenant,
            "user",
            &format!("{app}:u1"),
            "llm_tokens_month",
            100,
        )
        .await
        .unwrap();
    let turn: Value = client
        .post(format!("{base}/v1/conversations/{id}/turns"))
        .bearer_auth(grant_token)
        .json(&json!({"text": "Hello"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(turn["reply"], "Hi there");
    assert_eq!(llm.received_requests().await.unwrap().len(), 1);
    assert_eq!(
        quota_used(&store, tenant, app, "u1", "llm_tokens_month").await,
        4
    );

    let audio_url = format!("{base}{}", turn["audio_url"].as_str().unwrap());
    let denied_tts = client
        .post(&audio_url)
        .bearer_auth(grant_token)
        .send()
        .await
        .unwrap();
    assert_eq!(denied_tts.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
    let body: Value = denied_tts.json().await.unwrap();
    assert_eq!(body["dimension"], "tts_characters_month");
    assert_eq!(tts.received_requests().await.unwrap().len(), 0);

    store
        .set_quota_policy(
            tenant,
            "user",
            &format!("{app}:u1"),
            "tts_characters_month",
            100,
        )
        .await
        .unwrap();
    let allowed_tts = client
        .post(&audio_url)
        .bearer_auth(grant_token)
        .send()
        .await
        .unwrap();
    assert_eq!(allowed_tts.status(), reqwest::StatusCode::ACCEPTED);
    assert_eq!(allowed_tts.bytes().await.unwrap().as_ref(), b"reply-audio");
    assert_eq!(tts.received_requests().await.unwrap().len(), 1);
    assert_eq!(
        quota_used(&store, tenant, app, "u1", "tts_characters_month").await,
        8
    );
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn conversation_socket_reserves_tts_before_synthesis() {
    let store = Store::connect(&database_url()).await.unwrap();
    let (tenant, app, _owner) = fresh_owner(&store, "conv-socket-quota").await;
    let key = issue_key(&store, app, &all_scopes_vec()).await;
    let root = std::env::temp_dir().join(format!("sap-conv-socket-{}", uuid::Uuid::new_v4()));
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
    let state = state_with(&store, &root, |state| {
        state.live_transcriber = Some(Arc::new(FakeLive));
        state.agent = Some(Arc::new(AgentService::new(
            llm.uri(),
            "test".into(),
            None,
            "system".into(),
        )));
        state.tts = Some(Arc::new(TtsService::new(
            Some(tts.uri()),
            None,
            "default".into(),
        )));
    });
    let (base, server) = spawn(state).await;
    let client = reqwest::Client::new();

    store
        .set_quota_policy(
            tenant,
            "user",
            &format!("{app}:u-sock"),
            "llm_tokens_month",
            100,
        )
        .await
        .unwrap();
    store
        .set_quota_policy(
            tenant,
            "user",
            &format!("{app}:u-sock"),
            "tts_characters_month",
            1,
        )
        .await
        .unwrap();
    let conversation: Value = client
        .post(format!("{base}/v1/conversations"))
        .bearer_auth(&key)
        .json(&json!({
            "destination": "local",
            "wake_phrases": ["hey"],
            "end_of_thought_silence_ms": 200,
            "language": "en",
            "grant": {"user_ref": "u-sock"}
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
    let grant_token = conversation["grant"]["token"].as_str().unwrap();
    let ticket: Value = client
        .post(format!("{base}/v1/live-tickets"))
        .bearer_auth(grant_token)
        .json(&json!({
            "resource_kind": "conversation",
            "resource_id": id,
            "operation": "stream"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let ws_url = format!(
        "ws://{}/v1/conversations/{id}/stream",
        base.trim_start_matches("http://")
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(ws_url).await.unwrap();
    socket
        .send(auth_message(ticket["ticket"].as_str().unwrap()))
        .await
        .unwrap();
    let frame = sap_server::upload::encode_chunk(0, 0, 0, &wav_bytes());
    socket.send(Message::binary(frame)).await.unwrap();
    let mut saw_assistant = false;
    let mut saw_quota_error = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline && !(saw_assistant && saw_quota_error) {
        let message = tokio::time::timeout(Duration::from_millis(500), socket.next())
            .await
            .ok()
            .flatten()
            .and_then(Result::ok);
        if let Some(Message::Text(text)) = message {
            let value: Value = serde_json::from_str(&text).unwrap();
            if value["type"] == "assistant_text" {
                assert_eq!(value["text"], "Hello back");
                saw_assistant = true;
            }
            if value["type"] == "error"
                && value["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("tts_characters_month"))
            {
                saw_quota_error = true;
            }
        }
    }
    assert!(saw_assistant && saw_quota_error);
    assert_eq!(tts.received_requests().await.unwrap().len(), 0);
    assert_eq!(llm.received_requests().await.unwrap().len(), 1);
    assert_eq!(
        quota_used(&store, tenant, app, "u-sock", "tts_characters_month").await,
        0
    );
    assert!(quota_used(&store, tenant, app, "u-sock", "llm_tokens_month").await > 0);
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn live_session_websocket_and_conversation_stop_quotas_are_enforced_released() {
    let store = Store::connect(&database_url()).await.unwrap();
    let (tenant, _app, _owner) = fresh_owner(&store, "live-quota").await;
    let key = issue_key(&store, _app, &all_scopes_vec()).await;
    let root = std::env::temp_dir().join(format!("sap-live-quota-{}", uuid::Uuid::new_v4()));
    let state = state_with(&store, &root, |_| {});
    let (base, server) = spawn(state).await;
    let client = reqwest::Client::new();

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
    let first: Value = client
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(&key)
        .json(&json!({"destination": "local"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let recording_id = first["recording_id"].as_str().unwrap();
    let denied = client
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(&key)
        .json(&json!({"destination": "local"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
    let body: Value = denied.json().await.unwrap();
    assert_eq!(body["dimension"], "concurrent_live_sessions");
    assert_eq!(
        client
            .delete(format!("{base}/v1/recordings/{recording_id}"))
            .bearer_auth(&key)
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::NO_CONTENT
    );
    let second: Value = client
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(&key)
        .json(&json!({"destination": "local"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let second_recording_id = second["recording_id"].as_str().unwrap().to_owned();
    let session_stream_url = format!("{base}{}", second["session_stream_url"].as_str().unwrap());

    store
        .set_quota_policy(tenant, "tenant", &tenant.to_string(), "ws_connections", 1)
        .await
        .unwrap();
    let ws_url = session_stream_url.replace("http://", "ws://");
    let socket = ws_connect_with_bearer(&ws_url, &key).await.unwrap();
    let limited = client
        .get(&session_stream_url)
        .bearer_auth(&key)
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        .send()
        .await
        .unwrap();
    assert_eq!(limited.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
    drop(socket);
    assert_eq!(
        client
            .delete(format!("{base}/v1/recordings/{second_recording_id}"))
            .bearer_auth(&key)
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::NO_CONTENT
    );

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
    let conversation: Value = client
        .post(format!("{base}/v1/conversations"))
        .bearer_auth(&key)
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
    let session_id = conversation["session_id"].as_str().unwrap();
    assert_eq!(
        client
            .post(format!("{base}/v1/conversations/{conversation_id}/stop"))
            .bearer_auth(&key)
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::NO_CONTENT
    );
    let session: Value = client
        .get(format!("{base}/v1/sessions/{session_id}"))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(session["status"], "closed");
    let next: Value = client
        .post(format!("{base}/v1/conversations"))
        .bearer_auth(&key)
        .json(&json!({"destination": "local"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(next["id"].as_str().is_some());
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn user_scoped_live_sessions_and_grant_validation_cleanup_are_atomic() {
    let store = Store::connect(&database_url()).await.unwrap();
    let (tenant, app, owner) = fresh_owner(&store, "user-live-quota").await;
    let key = issue_key(&store, app, &all_scopes_vec()).await;
    let root = std::env::temp_dir().join(format!("sap-user-live-{}", uuid::Uuid::new_v4()));
    let state = state_with(&store, &root, |_| {});
    let (base, server) = spawn(state).await;
    let client = reqwest::Client::new();
    for user in ["u-rec", "u-conv", "u-fail"] {
        store
            .set_quota_policy(
                tenant,
                "user",
                &format!("{app}:{user}"),
                "concurrent_live_sessions",
                1,
            )
            .await
            .unwrap();
    }
    let first: Value = client
        .post(format!("{base}/v1/recordings"))
        .bearer_auth(&key)
        .json(&json!({
            "source": "live",
            "destination": "local",
            "grant": {"user_ref": "u-rec"}
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(first["grant"]["token"].as_str().is_some());
    let second = client
        .post(format!("{base}/v1/recordings"))
        .bearer_auth(&key)
        .json(&json!({
            "source": "live",
            "destination": "local",
            "grant": {"user_ref": "u-rec"}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(second.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
    let body: Value = second.json().await.unwrap();
    assert_eq!(body["dimension"], "concurrent_live_sessions");

    let conv: Value = client
        .post(format!("{base}/v1/conversations"))
        .bearer_auth(&key)
        .json(&json!({
            "destination": "local",
            "grant": {"user_ref": "u-conv"}
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(conv["grant"]["token"].as_str().is_some());
    let conv_second = client
        .post(format!("{base}/v1/conversations"))
        .bearer_auth(&key)
        .json(&json!({
            "destination": "local",
            "grant": {"user_ref": "u-conv"}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(conv_second.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);

    let sessions_before: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sessions WHERE tenant_id = $1 AND app_id = $2")
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
    let conversations_before: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM conversations WHERE tenant_id = $1 AND app_id = $2",
    )
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    let invalid = client
        .post(format!("{base}/v1/conversations"))
        .bearer_auth(&key)
        .json(&json!({
            "destination": "local",
            "grant": {"user_ref": "u-fail", "role": "sysadmin"}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), reqwest::StatusCode::BAD_REQUEST);
    let sessions_after: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sessions WHERE tenant_id = $1 AND app_id = $2")
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
    let conversations_after: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM conversations WHERE tenant_id = $1 AND app_id = $2",
    )
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(sessions_before, sessions_after);
    assert_eq!(conversations_before, conversations_after);
    let valid = client
        .post(format!("{base}/v1/conversations"))
        .bearer_auth(&key)
        .json(&json!({
            "destination": "local",
            "grant": {"user_ref": "u-fail"}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(valid.status(), reqwest::StatusCode::OK);
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn upload_flow_app_key_tickets_and_events_ticket_work_against_real_server() {
    let store = Store::connect(&database_url()).await.unwrap();
    let (_tenant, app, owner) = fresh_owner(&store, "upload-flow").await;
    let key = issue_key(&store, app, &all_scopes_vec()).await;
    let root = std::env::temp_dir().join(format!("sap-upload-flow-{}", uuid::Uuid::new_v4()));
    let state = state_with(&store, &root, |_| {});
    let (base, server) = spawn(state).await;
    let client = reqwest::Client::new();
    let payload = b"upload-flow-audio".to_vec();
    let checksum = sap_server::upload::sha256_hex(&payload);
    let created: Value = client
        .post(format!("{base}/v1/recordings"))
        .bearer_auth(&key)
        .json(&json!({
            "source": "upload",
            "destination": "local",
            "expected_size_bytes": payload.len(),
            "checksum_sha256": checksum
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
    let session_id = created["session_id"]
        .as_str()
        .unwrap()
        .parse::<uuid::Uuid>()
        .unwrap();
    let ticket: Value = client
        .post(format!("{base}/v1/live-tickets"))
        .bearer_auth(&key)
        .json(&json!({
            "resource_kind": "recording",
            "resource_id": recording_id,
            "operation": "stream"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let ws_url = format!(
        "ws://{}/v1/recordings/{recording_id}/stream",
        base.trim_start_matches("http://")
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(ws_url).await.unwrap();
    socket
        .send(auth_message(ticket["ticket"].as_str().unwrap()))
        .await
        .unwrap();
    let frame = sap_server::upload::encode_chunk(0, 0, 0, &payload);
    socket.send(Message::binary(frame)).await.unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut acked = false;
    while std::time::Instant::now() < deadline && !acked {
        if let Some(Ok(Message::Text(text))) =
            tokio::time::timeout(Duration::from_millis(250), socket.next())
                .await
                .ok()
                .flatten()
        {
            let value: Value = serde_json::from_str(&text).unwrap();
            if value["type"] == "chunk_ack" {
                acked = true;
            }
        }
    }
    assert!(acked);
    socket
        .send(Message::text(
            json!({"type": "finalize", "checksum_sha256": checksum}).to_string(),
        ))
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut closed = false;
    while std::time::Instant::now() < deadline && !closed {
        if let Some(Ok(Message::Text(text))) =
            tokio::time::timeout(Duration::from_millis(250), socket.next())
                .await
                .ok()
                .flatten()
        {
            let value: Value = serde_json::from_str(&text).unwrap();
            if value["type"] == "closed" {
                closed = true;
            }
        }
    }
    assert!(closed);
    let chunks = store
        .list_session_chunks(owner, sap_domain::SessionId(session_id))
        .await
        .unwrap();
    assert_eq!(chunks.len(), 1);

    let events_ticket: Value = client
        .post(format!("{base}/v1/live-tickets"))
        .bearer_auth(&key)
        .json(&json!({
            "resource_kind": "recording",
            "resource_id": recording_id,
            "operation": "events"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let ws_url = format!(
        "ws://{}/v1/recordings/{recording_id}/events/stream",
        base.trim_start_matches("http://")
    );
    let (mut events_socket, _) = tokio_tungstenite::connect_async(ws_url).await.unwrap();
    events_socket
        .send(auth_message(events_ticket["ticket"].as_str().unwrap()))
        .await
        .unwrap();
    let mut saw_snapshot = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline && !saw_snapshot {
        if let Some(Ok(Message::Text(text))) =
            tokio::time::timeout(Duration::from_millis(250), events_socket.next())
                .await
                .ok()
                .flatten()
        {
            let value: Value = serde_json::from_str(&text).unwrap();
            if value["type"] == "snapshot" {
                saw_snapshot = true;
            }
        }
    }
    assert!(saw_snapshot);

    let grant: Value = client
        .post(format!("{base}/v1/recordings/{recording_id}/grants"))
        .bearer_auth(&key)
        .json(&json!({"user_ref": "observer-user"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let grant_token = grant["token"].as_str().unwrap();
    let grant_events_ticket: Value = client
        .post(format!("{base}/v1/live-tickets"))
        .bearer_auth(grant_token)
        .json(&json!({
            "resource_kind": "recording",
            "resource_id": recording_id,
            "operation": "events"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let ws_url = format!(
        "ws://{}/v1/recordings/{recording_id}/events/stream",
        base.trim_start_matches("http://")
    );
    let (mut grant_socket, _) = tokio_tungstenite::connect_async(ws_url).await.unwrap();
    grant_socket
        .send(auth_message(
            grant_events_ticket["ticket"].as_str().unwrap(),
        ))
        .await
        .unwrap();
    let mut saw_snapshot = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline && !saw_snapshot {
        if let Some(Ok(Message::Text(text))) =
            tokio::time::timeout(Duration::from_millis(250), grant_socket.next())
                .await
                .ok()
                .flatten()
        {
            let value: Value = serde_json::from_str(&text).unwrap();
            if value["type"] == "snapshot" {
                saw_snapshot = true;
            }
        }
    }
    assert!(saw_snapshot);
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn model_proxy_accepts_delegated_grants() {
    let store = Store::connect(&database_url()).await.unwrap();
    let (_tenant, app, _owner) = fresh_owner(&store, "model-grant").await;
    let key = issue_key(&store, app, &all_scopes_vec()).await;
    let root = std::env::temp_dir().join(format!("sap-model-grant-{}", uuid::Uuid::new_v4()));
    tokio::fs::create_dir_all(root.join("cache/test-model"))
        .await
        .unwrap();
    std::fs::write(root.join("cache/test-model/model.bin"), b"model-bytes").unwrap();
    let checksum = sap_server::upload::sha256_hex(b"model-bytes");
    std::fs::write(root.join("cache/test-model/model.bin.sha256"), &checksum).unwrap();
    let manifest_path = root.join("manifest.json");
    std::fs::write(
        &manifest_path,
        json!({
            "models": [{
                "id": "test-model",
                "name": "Test Model",
                "files": [{
                    "name": "model.bin",
                    "url": "http://127.0.0.1:1/unused",
                    "sha256": checksum,
                    "size_bytes": 11
                }]
            }]
        })
        .to_string(),
    )
    .unwrap();
    let models = ModelStore::from_path(&manifest_path, root.join("cache")).unwrap();
    let state = state_with(&store, &root.join("audio"), |state| {
        state.models = Some(Arc::new(models));
    });
    let (base, server) = spawn(state).await;
    let client = reqwest::Client::new();
    let speaker: Value = client
        .post(format!("{base}/v1/speakers"))
        .bearer_auth(&key)
        .json(&json!({
            "external_id": format!("model-{}", uuid::Uuid::new_v4()),
            "grant": {"user_ref": "model-user"}
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let grant = speaker["grant"]["token"].as_str().unwrap();
    let manifest: Value = client
        .get(format!("{base}/v1/models"))
        .bearer_auth(grant)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(manifest["models"][0]["id"], "test-model");
    let file = client
        .get(format!("{base}/v1/models/test-model/files/model.bin"))
        .bearer_auth(grant)
        .send()
        .await
        .unwrap();
    assert_eq!(file.status(), reqwest::StatusCode::OK);
    assert_eq!(file.bytes().await.unwrap().as_ref(), b"model-bytes");
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn speaker_upload_quota_and_orphan_cleanup_and_upload_blob_cleanup() {
    let store = Store::connect(&database_url()).await.unwrap();
    let (tenant, app, owner) = fresh_owner(&store, "snippet-quota").await;
    let key = issue_key(&store, app, &all_scopes_vec()).await;
    let root = std::env::temp_dir().join(format!("sap-snippet-quota-{}", uuid::Uuid::new_v4()));
    let state = state_with(&store, &root, |state| {
        state.embedder = Some(Arc::new(FakeEmbedder));
    });
    let (base, server) = spawn(state).await;
    let client = reqwest::Client::new();
    store
        .set_quota_policy(
            tenant,
            "tenant",
            &tenant.to_string(),
            "uploaded_bytes_month",
            5,
        )
        .await
        .unwrap();
    let speaker: Value = client
        .post(format!("{base}/v1/speakers"))
        .bearer_auth(&key)
        .json(&json!({"external_id": format!("quota-{}", uuid::Uuid::new_v4())}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let speaker_id = speaker["id"].as_str().unwrap();
    let denied = client
        .post(format!("{base}/v1/speakers/{speaker_id}/samples"))
        .bearer_auth(&key)
        .body(b"123456".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
    let body: Value = denied.json().await.unwrap();
    assert_eq!(body["dimension"], "uploaded_bytes_month");
    let detail: Value = client
        .get(format!("{base}/v1/speakers/{speaker_id}"))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(detail["samples"].as_array().unwrap().is_empty());

    let grant: Value = client
        .post(format!("{base}/v1/speakers/{speaker_id}/grants"))
        .bearer_auth(&key)
        .json(&json!({"user_ref": "u-sample"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let grant_token = grant["token"].as_str().unwrap();
    store
        .set_quota_policy(
            tenant,
            "user",
            &format!("{app}:u-sample"),
            "uploaded_bytes_month",
            3,
        )
        .await
        .unwrap();
    let denied_grant = client
        .post(format!("{base}/v1/speakers/{speaker_id}/samples"))
        .bearer_auth(grant_token)
        .body(b"1234".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(
        denied_grant.status(),
        reqwest::StatusCode::TOO_MANY_REQUESTS
    );
    store
        .set_quota_policy(
            tenant,
            "user",
            &format!("{app}:u-sample"),
            "uploaded_bytes_month",
            100,
        )
        .await
        .unwrap();
    let allowed_grant = client
        .post(format!("{base}/v1/speakers/{speaker_id}/samples"))
        .bearer_auth(grant_token)
        .body(b"1234".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(allowed_grant.status(), reqwest::StatusCode::OK);
    assert_eq!(
        quota_used(&store, tenant, app, "u-sample", "uploaded_bytes_month").await,
        4
    );

    let speakers_before: i64 =
        sqlx::query_scalar("SELECT count(*) FROM speakers WHERE tenant_id = $1 AND app_id = $2")
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
    let external_id = format!("orphan-speaker-{}", uuid::Uuid::new_v4());
    let invalid_speaker = client
        .post(format!("{base}/v1/speakers"))
        .bearer_auth(&key)
        .json(&json!({
            "external_id": external_id,
            "grant": {"user_ref": "orphan", "role": "sysadmin"}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid_speaker.status(), reqwest::StatusCode::BAD_REQUEST);
    let speakers_after: i64 =
        sqlx::query_scalar("SELECT count(*) FROM speakers WHERE tenant_id = $1 AND app_id = $2")
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(speakers_before, speakers_after);
    let reused = client
        .post(format!("{base}/v1/speakers"))
        .bearer_auth(&key)
        .json(&json!({"external_id": external_id}))
        .send()
        .await
        .unwrap();
    assert_eq!(reused.status(), reqwest::StatusCode::OK);

    let tts_before: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tts_requests WHERE tenant_id = $1 AND app_id = $2",
    )
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    let invalid_tts = client
        .post(format!("{base}/v1/tts/requests"))
        .bearer_auth(&key)
        .json(&json!({"grant": {"user_ref": "orphan", "role": "sysadmin"}}))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid_tts.status(), reqwest::StatusCode::BAD_REQUEST);
    let tts_after: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tts_requests WHERE tenant_id = $1 AND app_id = $2",
    )
    .bind(owner.tenant_id.0)
    .bind(owner.app_id.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(tts_before, tts_after);

    store
        .set_quota_policy(
            tenant,
            "tenant",
            &tenant.to_string(),
            "uploaded_bytes_month",
            100,
        )
        .await
        .unwrap();
    store
        .set_quota_policy(tenant, "tenant", &tenant.to_string(), "stored_bytes", 3)
        .await
        .unwrap();
    let files_before = files_under(&root);
    let recordings_before: i64 =
        sqlx::query_scalar("SELECT count(*) FROM recordings WHERE tenant_id = $1 AND app_id = $2")
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
    let sessions_before_upload: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sessions WHERE tenant_id = $1 AND app_id = $2")
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
    let rejected_upload = client
        .post(format!("{base}/v1/audio?destination=local"))
        .bearer_auth(&key)
        .body(b"12345".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(
        rejected_upload.status(),
        reqwest::StatusCode::TOO_MANY_REQUESTS
    );
    let body: Value = rejected_upload.json().await.unwrap();
    assert_eq!(body["dimension"], "stored_bytes");
    assert_eq!(files_before, files_under(&root));
    let recordings_after: i64 =
        sqlx::query_scalar("SELECT count(*) FROM recordings WHERE tenant_id = $1 AND app_id = $2")
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
    let sessions_after_upload: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sessions WHERE tenant_id = $1 AND app_id = $2")
            .bind(owner.tenant_id.0)
            .bind(owner.app_id.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(recordings_before, recordings_after);
    assert_eq!(sessions_before_upload, sessions_after_upload);
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn grant_revocation_requires_management_scope_and_ticket_handshakes_are_rate_limited() {
    let store = Store::connect(&database_url()).await.unwrap();
    let (tenant, app, _owner) = fresh_owner(&store, "grant-manage").await;
    let key = issue_key(&store, app, &all_scopes_vec()).await;
    let limited_key = issue_key(&store, app, &["jobs:read".to_owned()]).await;
    let root = std::env::temp_dir().join(format!("sap-grant-manage-{}", uuid::Uuid::new_v4()));
    let state = state_with(&store, &root, |_| {});
    let (base, server) = spawn(state).await;
    let client = reqwest::Client::new();
    let created: Value = client
        .post(format!("{base}/v1/recordings"))
        .bearer_auth(&key)
        .json(&json!({
            "source": "upload",
            "destination": "local",
            "expected_size_bytes": 1,
            "grant": {"user_ref": "revoke-me"}
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let grant_id = created["grant"]["id"].as_str().unwrap();
    let denied = client
        .delete(format!("{base}/v1/grants/{grant_id}"))
        .bearer_auth(&limited_key)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), reqwest::StatusCode::FORBIDDEN);
    let allowed = client
        .delete(format!("{base}/v1/grants/{grant_id}"))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap();
    assert_eq!(allowed.status(), reqwest::StatusCode::OK);

    let recording_id = created["id"].as_str().unwrap();
    let mut tickets = Vec::new();
    for _ in 0..2 {
        let ticket: Value = client
            .post(format!("{base}/v1/live-tickets"))
            .bearer_auth(&key)
            .json(&json!({
                "resource_kind": "recording",
                "resource_id": recording_id,
                "operation": "stream"
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        tickets.push(ticket["ticket"].as_str().unwrap().to_owned());
    }
    store
        .set_quota_policy(
            tenant,
            "tenant",
            &tenant.to_string(),
            "requests_per_minute",
            1,
        )
        .await
        .unwrap();
    sqlx::query("DELETE FROM rate_limit_counters WHERE tenant_id = $1")
        .bind(tenant.0)
        .execute(store.pool())
        .await
        .unwrap();
    let ws_url = format!(
        "ws://{}/v1/recordings/{recording_id}/stream",
        base.trim_start_matches("http://")
    );
    let (mut first, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    first.send(auth_message(&tickets[0])).await.unwrap();
    let opened = tokio::time::timeout(Duration::from_secs(2), first.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(opened, Message::Text(text) if text.contains("authenticated")));
    let (mut second, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    second.send(auth_message(&tickets[1])).await.unwrap();
    let mut limited = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < deadline && !limited {
        if let Some(Ok(Message::Text(text))) =
            tokio::time::timeout(Duration::from_millis(250), second.next())
                .await
                .ok()
                .flatten()
            && text.contains("rate_limited")
        {
            limited = true;
        }
    }
    assert!(limited);
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn denied_session_close_rolls_back_in_tx_quota_reservation() {
    let store = Store::connect(&database_url()).await.unwrap();
    let (tenant, _app, owner) = fresh_owner(&store, "rollback").await;
    store
        .set_quota_policy(tenant, "tenant", &tenant.to_string(), "concurrent_jobs", 0)
        .await
        .unwrap();
    let session = store
        .create_session(owner, "local", DraftMode::Server, "audio/wav", json!({}))
        .await
        .unwrap();
    store
        .add_session_chunk(owner, session, 0, 0, 0, "chunk", 1)
        .await
        .unwrap();
    let error = store.close_session(owner, session).await.unwrap_err();
    assert!(matches!(error, sap_store::StoreError::QuotaExceeded { .. }));
    let reservations: i64 =
        sqlx::query_scalar("SELECT count(*) FROM quota_reservations WHERE tenant_id = $1")
            .bind(tenant.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(reservations, 0);
    let reserved: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(reserved), 0)::bigint FROM quota_usage WHERE tenant_id = $1",
    )
    .bind(tenant.0)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(reserved, 0);
}
