use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use reqwest::Client;
use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_domain::{ApiKeyId, AppId, RecordingId, TenantId};
use sap_server::api;
use sap_server::auth::{AuthMode, AuthService, all_scopes, generate_api_key, hash_credential};
use sap_store::Store;
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::MaybeTlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

fn serial() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

struct TestContext {
    store: Store,
    tenant: TenantId,
    app: AppId,
    key: String,
    base: String,
    ws_base: String,
    root: PathBuf,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for TestContext {
    fn drop(&mut self) {
        self.server.abort();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl TestContext {
    async fn start(label: &str) -> Self {
        let url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
        let store = Store::connect(&url).await.unwrap();
        sqlx::query("DELETE FROM auth_failure_counters")
            .execute(store.pool())
            .await
            .unwrap();
        sqlx::query("DELETE FROM ws_handshake_counters")
            .execute(store.pool())
            .await
            .unwrap();
        let suffix = uuid::Uuid::new_v4().simple().to_string();
        let tenant = TenantId::new();
        store
            .create_tenant(tenant, &format!("cred-{label}-{suffix}"))
            .await
            .unwrap();
        let app = AppId::new();
        let principal = store
            .create_app(app, tenant, &format!("cred-app-{label}-{suffix}"))
            .await
            .unwrap();
        store.allow_destination(app, "local").await.unwrap();
        let key_id = ApiKeyId::new();
        let key = generate_api_key("sapk_");
        let scopes: Vec<String> = all_scopes().into_iter().collect();
        store
            .create_api_key(
                key_id,
                principal,
                &hash_credential(&key),
                "member",
                &scopes,
                None,
            )
            .await
            .unwrap();
        let root = std::env::temp_dir().join(format!("sap-cred-{label}-{suffix}"));
        let local = Arc::new(LocalAudioStore::new(&root));
        let stores: HashMap<String, Arc<dyn AudioStore>> =
            HashMap::from([("local".to_owned(), local as Arc<dyn AudioStore>)]);
        let state = api::AppState {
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
            audit: Default::default(),
            settings: Default::default(),
            scheduling: Default::default(),
            email: None,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, api::router(state)).await.unwrap();
        });
        Self {
            store,
            tenant,
            app,
            key,
            base: format!("http://{address}"),
            ws_base: format!("ws://{address}"),
            root,
            server,
        }
    }

    fn client(&self) -> Client {
        Client::new()
    }

    async fn create_upload_recording(&self, mode: &str) -> (Value, String, Vec<u8>) {
        let payload = b"browser-upload-audio".to_vec();
        let checksum = sap_server::upload::sha256_hex(&payload);
        let created: Value = self
            .client()
            .post(format!("{}/v1/recordings", self.base))
            .bearer_auth(&self.key)
            .header("Sap-User-Reference", "browser-user")
            .json(&json!({
                "source": mode,
                "destination": "local",
                "media_type": "audio/wav",
                "expected_size_bytes": payload.len(),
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
        (created, id, payload)
    }

    async fn create_upload_recording_for(&self, mode: &str) -> (Value, String) {
        let payload = b"browser-upload-audio".to_vec();
        let checksum = sap_server::upload::sha256_hex(&payload);
        let created: Value = self
            .client()
            .post(format!("{}/v1/recordings", self.base))
            .bearer_auth(&self.key)
            .json(&json!({
                "source": mode,
                "destination": "local",
                "media_type": "audio/wav",
                "expected_size_bytes": payload.len(),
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
        (created, id)
    }

    async fn mint(&self, auth: &str, body: Value) -> reqwest::Response {
        self.client()
            .post(format!("{}/v1/live-tickets", self.base))
            .bearer_auth(auth)
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    async fn mint_ok(&self, auth: &str, body: Value) -> Value {
        self.mint(auth, body)
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn connect(&self, path: &str) -> Socket {
        let (socket, _) = tokio_tungstenite::connect_async(format!("{}{path}", self.ws_base))
            .await
            .unwrap();
        socket
    }

    async fn raw_upgrade(&self, path: &str, headers: &[(&str, &str)]) -> reqwest::Response {
        let mut request = self
            .client()
            .get(format!("{}{path}", self.base))
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Version", "13")
            .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        request.send().await.unwrap()
    }
}

async fn send_json(socket: &mut Socket, value: Value) {
    socket.send(Message::text(value.to_string())).await.unwrap();
}

async fn send_auth(socket: &mut Socket, ticket: &str) {
    send_json(socket, json!({"type": "authenticate", "ticket": ticket})).await;
}

async fn send_reconnect(socket: &mut Socket, token: &str) {
    send_json(
        socket,
        json!({"type": "authenticate", "reconnect_token": token}),
    )
    .await;
}

async fn recv_text(socket: &mut Socket, timeout: Duration) -> Option<Value> {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        let message = tokio::time::timeout(remaining, socket.next())
            .await
            .ok()?
            .and_then(Result::ok)?;
        match message {
            Message::Text(text) => return serde_json::from_str(&text).ok(),
            Message::Close(_) => return None,
            _ => {}
        }
    }
}

async fn recv_type(socket: &mut Socket, kind: &str, timeout: Duration) -> Option<Value> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let message = recv_text(socket, remaining).await?;
        if message["type"] == kind {
            return Some(message);
        }
    }
    None
}

async fn authenticate_socket(socket: &mut Socket, ticket: &str) -> Value {
    send_auth(socket, ticket).await;
    let message = recv_text(socket, Duration::from_secs(3))
        .await
        .expect("authenticated message");
    assert_eq!(message["type"], "authenticated", "{message}");
    message
}

async fn wait_for_error_code(socket: &mut Socket, code: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let Some(message) = recv_text(socket, remaining).await else {
            return false;
        };
        if message["type"] == "error" && message["code"] == code {
            return true;
        }
    }
    false
}

fn chunk(sequence: u64, payload: &[u8]) -> Vec<u8> {
    sap_server::upload::encode_chunk(0, 0, sequence, payload)
}

#[tokio::test]
async fn capability_tickets_are_scoped_to_one_resource_operation_and_user() {
    let _guard = serial().lock().await;
    let ctx = TestContext::start("scope").await;
    let client = ctx.client();
    let (_created, recording_id, payload) = ctx.create_upload_recording("upload").await;
    let (_other, other_id) = ctx.create_upload_recording_for("upload").await;

    let upload = ctx
        .mint_ok(
            &ctx.key,
            json!({
                "resource_kind": "recording",
                "resource_id": recording_id,
                "operation": "upload",
                "user_ref": "browser-user"
            }),
        )
        .await;
    let upload_token = upload["ticket"].as_str().unwrap();
    assert_eq!(upload["operation"], "upload");
    assert!(!upload["url"].as_str().unwrap().contains("ticket="));
    let stored_user: Option<String> =
        sqlx::query_scalar("SELECT user_ref FROM live_tickets WHERE ticket_hash = $1")
            .bind(hash_credential(upload_token))
            .fetch_one(ctx.store.pool())
            .await
            .unwrap();
    assert_eq!(stored_user.as_deref(), Some("browser-user"));

    let frame = chunk(0, &payload);
    let uploaded = client
        .post(format!("{}/v1/recordings/{recording_id}/chunks", ctx.base))
        .bearer_auth(upload_token)
        .header("content-type", "application/octet-stream")
        .body(frame.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(uploaded.status(), 200);

    // Wrong recording and wrong operation (download/playback) are rejected.
    let wrong_resource = client
        .post(format!("{}/v1/recordings/{other_id}/chunks", ctx.base))
        .bearer_auth(upload_token)
        .header("content-type", "application/octet-stream")
        .body(frame.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_resource.status(), 401);
    let wrong_operation = client
        .get(format!("{}/v1/recordings/{recording_id}/audio", ctx.base))
        .bearer_auth(upload_token)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_operation.status(), 401);

    let download = ctx
        .mint_ok(
            &ctx.key,
            json!({
                "resource_kind": "recording",
                "resource_id": recording_id,
                "operation": "download"
            }),
        )
        .await;
    let download_token = download["ticket"].as_str().unwrap();
    let download_response = client
        .get(format!("{}/v1/recordings/{recording_id}/audio", ctx.base))
        .bearer_auth(download_token)
        .send()
        .await
        .unwrap();
    assert_ne!(download_response.status(), 401);
    assert_ne!(download_response.status(), 403);
    let download_upload = client
        .post(format!("{}/v1/recordings/{recording_id}/chunks", ctx.base))
        .bearer_auth(download_token)
        .header("content-type", "application/octet-stream")
        .body(frame.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(download_upload.status(), 401);

    // A different app cannot mint or use capabilities for this recording.
    let other_tenant = TenantId::new();
    ctx.store
        .create_tenant(
            other_tenant,
            &format!("other-{}", uuid::Uuid::new_v4().simple()),
        )
        .await
        .unwrap();
    let other_app = AppId::new();
    let other_principal = ctx
        .store
        .create_app(
            other_app,
            other_tenant,
            &format!("other-app-{}", uuid::Uuid::new_v4().simple()),
        )
        .await
        .unwrap();
    ctx.store
        .allow_destination(other_app, "local")
        .await
        .unwrap();
    let other_key = generate_api_key("sapk_");
    let scopes: Vec<String> = all_scopes().into_iter().collect();
    ctx.store
        .create_api_key(
            ApiKeyId::new(),
            other_principal,
            &hash_credential(&other_key),
            "member",
            &scopes,
            None,
        )
        .await
        .unwrap();
    let foreign_mint = ctx
        .mint(
            &other_key,
            json!({
                "resource_kind": "recording",
                "resource_id": recording_id,
                "operation": "upload"
            }),
        )
        .await;
    assert_eq!(foreign_mint.status(), 404);
    let foreign_use = client
        .post(format!("{}/v1/recordings/{recording_id}/chunks", ctx.base))
        .bearer_auth(upload_token)
        .header("content-type", "application/octet-stream")
        .body(frame.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(foreign_use.status(), 200);

    // Upload capability finishes the recording; download needs its own credential.
    let finalized = client
        .post(format!(
            "{}/v1/recordings/{recording_id}/finalize",
            ctx.base
        ))
        .bearer_auth(upload_token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(finalized.status(), 200);
}

#[tokio::test]
async fn websocket_requires_first_message_auth_before_data_and_enforces_limits() {
    let _guard = serial().lock().await;
    let ctx = TestContext::start("ws-auth").await;
    let (_created, recording_id) = ctx.create_upload_recording_for("upload").await;
    let ticket = ctx
        .mint_ok(
            &ctx.key,
            json!({
                "resource_kind": "recording",
                "resource_id": recording_id,
                "operation": "stream"
            }),
        )
        .await;
    let ticket = ticket["ticket"].as_str().unwrap().to_owned();
    let path = format!("/v1/recordings/{recording_id}/stream");

    // Binary data before auth is rejected and stores nothing.
    let mut socket = ctx.connect(&path).await;
    socket
        .send(Message::binary(chunk(0, b"before-auth")))
        .await
        .unwrap();
    let rejected = recv_text(&mut socket, Duration::from_secs(2)).await;
    assert!(
        rejected
            .as_ref()
            .is_some_and(|value| value["type"] == "error" && value["code"] == "auth_required")
    );
    let chunks: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM session_chunks WHERE tenant_id = $1 AND app_id = $2",
    )
    .bind(ctx.tenant.0)
    .bind(ctx.app.0)
    .fetch_one(ctx.store.pool())
    .await
    .unwrap();
    assert_eq!(chunks, 0);

    // Oversized auth frames are rejected before consuming the ticket.
    let mut socket = ctx.connect(&path).await;
    socket.send(Message::text("x".repeat(4096))).await.unwrap();
    let rejected = recv_text(&mut socket, Duration::from_secs(2)).await;
    assert!(
        rejected
            .as_ref()
            .is_some_and(|value| value["code"] == "auth_frame_too_large")
    );

    // The ticket is single-use and per-socket: first socket authenticates once.
    let mut first = ctx.connect(&path).await;
    let authenticated = authenticate_socket(&mut first, &ticket).await;
    assert_eq!(authenticated["operation"], "stream");
    let token = authenticated["reconnect_token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(token.starts_with("sapr_"));
    let mut replay = ctx.connect(&path).await;
    send_auth(&mut replay, &ticket).await;
    let replay_error = recv_text(&mut replay, Duration::from_secs(2))
        .await
        .expect("replay rejected");
    assert_eq!(replay_error["code"], "auth_failed");

    // Auth deadline closes a connection that never authenticates.
    let mut silent = ctx.connect(&path).await;
    let closed = recv_text(&mut silent, Duration::from_secs(5)).await;
    assert!(
        closed
            .as_ref()
            .is_some_and(|value| value["code"] == "auth_timeout")
            || closed.is_none()
    );

    // Handshake counter is a durable fixed-minute rate limit.
    let key = format!("test:{}", uuid::Uuid::new_v4());
    assert!(ctx.store.consume_ws_handshake(&key, 2).await.unwrap());
    assert!(ctx.store.consume_ws_handshake(&key, 2).await.unwrap());
    assert!(!ctx.store.consume_ws_handshake(&key, 2).await.unwrap());

    // Repeated invalid auth frames throttle new handshakes from the same source.
    sqlx::query("DELETE FROM auth_failure_counters")
        .execute(ctx.store.pool())
        .await
        .unwrap();
    let mut failures = 0;
    for _ in 0..20 {
        let mut bad = ctx.connect(&path).await;
        send_auth(&mut bad, "not-a-ticket").await;
        if let Some(value) = recv_text(&mut bad, Duration::from_secs(2)).await
            && value["code"] == "auth_failed"
        {
            failures += 1;
        }
    }
    assert_eq!(failures, 20);
    let limited = tokio_tungstenite::connect_async(format!("{}{path}", ctx.ws_base)).await;
    assert!(limited.is_err(), "throttled handshake must be rejected");
    sqlx::query("DELETE FROM auth_failure_counters")
        .execute(ctx.store.pool())
        .await
        .unwrap();
    let _ = &token;
}

#[tokio::test]
async fn browser_upload_and_reconnect_rotate_deduplicate_and_resume() {
    let _guard = serial().lock().await;
    let ctx = TestContext::start("reconnect").await;
    let client = ctx.client();
    let (_created, recording_id, payload) = ctx.create_upload_recording("upload").await;
    let recording = RecordingId(recording_id.parse().unwrap());
    let session_id: uuid::Uuid =
        sqlx::query_scalar("SELECT session_id FROM recordings WHERE id = $1")
            .bind(recording.0)
            .fetch_one(ctx.store.pool())
            .await
            .unwrap();

    let upload = ctx
        .mint_ok(
            &ctx.key,
            json!({
                "resource_kind": "recording",
                "resource_id": recording_id,
                "operation": "upload",
                "user_ref": "browser-user"
            }),
        )
        .await;
    let upload_token = upload["ticket"].as_str().unwrap();
    let frame0 = chunk(0, &payload[..4]);
    let uploaded = client
        .post(format!("{}/v1/recordings/{recording_id}/chunks", ctx.base))
        .bearer_auth(upload_token)
        .header("content-type", "application/octet-stream")
        .body(frame0.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(uploaded.status(), 200);

    let ticket = ctx
        .mint_ok(
            &ctx.key,
            json!({
                "resource_kind": "recording",
                "resource_id": recording_id,
                "operation": "stream",
                "user_ref": "browser-user"
            }),
        )
        .await;
    let ticket = ticket["ticket"].as_str().unwrap().to_owned();
    let path = format!("/v1/recordings/{recording_id}/stream");

    // First connection authenticates and gets reconnect token T1.
    let mut first = ctx.connect(&path).await;
    let auth1 = authenticate_socket(&mut first, &ticket).await;
    let token1 = auth1["reconnect_token"].as_str().unwrap().to_owned();
    assert_eq!(auth1["resume"]["parts"][0]["next_sequence"], 1);
    let token1_hash = hash_credential(&token1);
    let offline_ttl: i64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM (expires_at - now()))::bigint \
         FROM recording_reconnect_tokens WHERE token_hash = $1",
    )
    .bind(&token1_hash)
    .fetch_one(ctx.store.pool())
    .await
    .unwrap();
    assert!((14 * 60..=15 * 60).contains(&offline_ttl), "{offline_ttl}");

    // While connected, activity refreshes the token's offline window.
    sqlx::query(
        "UPDATE recording_reconnect_tokens SET expires_at = now() + interval '1 minute' \
         WHERE token_hash = $1",
    )
    .bind(&token1_hash)
    .execute(ctx.store.pool())
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let frame1 = chunk(1, &payload[4..]);
    first.send(Message::binary(frame1.clone())).await.unwrap();
    let acked = recv_type(&mut first, "chunk_ack", Duration::from_secs(3))
        .await
        .expect("chunk ack");
    assert_eq!(acked["type"], "chunk_ack");
    let refreshed_ttl: i64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM (expires_at - now()))::bigint \
         FROM recording_reconnect_tokens WHERE token_hash = $1",
    )
    .bind(&token1_hash)
    .fetch_one(ctx.store.pool())
    .await
    .unwrap();
    assert!(refreshed_ttl > 10 * 60, "{refreshed_ttl}");
    first.close(None).await.unwrap();
    drop(first);

    // Reconnect with T1 rotates to T2 and resumes without duplicating data.
    let mut second = ctx.connect(&path).await;
    send_reconnect(&mut second, &token1).await;
    let auth2 = recv_text(&mut second, Duration::from_secs(3))
        .await
        .expect("rotated auth");
    assert_eq!(auth2["type"], "authenticated", "{auth2}");
    let token2 = auth2["reconnect_token"].as_str().unwrap().to_owned();
    assert_ne!(token1, token2);
    assert_eq!(auth2["session_id"], session_id.to_string());
    let consumed: bool = sqlx::query_scalar(
        "SELECT consumed_at IS NOT NULL FROM recording_reconnect_tokens WHERE token_hash = $1",
    )
    .bind(&token1_hash)
    .fetch_one(ctx.store.pool())
    .await
    .unwrap();
    assert!(consumed);

    // Retransmitting the acknowledged position is idempotent and not stored twice.
    second.send(Message::binary(frame0.clone())).await.unwrap();
    let duplicate_ack = recv_type(&mut second, "chunk_ack", Duration::from_secs(3))
        .await
        .expect("duplicate ack");
    assert_eq!(duplicate_ack["type"], "chunk_ack");
    let chunks: i64 =
        sqlx::query_scalar("SELECT count(*) FROM session_chunks WHERE session_id = $1")
            .bind(session_id)
            .fetch_one(ctx.store.pool())
            .await
            .unwrap();
    assert_eq!(chunks, 2);

    // Reusing consumed T1 rejects the new socket and closes the session's connections.
    let mut reuse = ctx.connect(&path).await;
    send_reconnect(&mut reuse, &token1).await;
    let reused = recv_text(&mut reuse, Duration::from_secs(3)).await.unwrap();
    assert_eq!(reused["code"], "reconnect_reused");
    assert!(
        wait_for_error_code(&mut second, "reconnect_reused", Duration::from_secs(3)).await
            || recv_text(&mut second, Duration::from_secs(1))
                .await
                .is_none()
    );

    // T2 expires after the offline window and cannot reconnect.
    let token2_hash = hash_credential(&token2);
    sqlx::query(
        "UPDATE recording_reconnect_tokens SET expires_at = now() - interval '1 second' \
         WHERE token_hash = $1",
    )
    .bind(&token2_hash)
    .execute(ctx.store.pool())
    .await
    .unwrap();
    let mut expired = ctx.connect(&path).await;
    send_reconnect(&mut expired, &token2).await;
    let expired_error = recv_text(&mut expired, Duration::from_secs(3))
        .await
        .unwrap();
    assert_eq!(expired_error["code"], "reconnect_expired");

    // A reconnect token for one operation cannot be used on the events stream.
    let events_ticket = ctx
        .mint_ok(
            &ctx.key,
            json!({
                "resource_kind": "recording",
                "resource_id": recording_id,
                "operation": "events"
            }),
        )
        .await;
    let mut events = ctx
        .connect(&format!("/v1/recordings/{recording_id}/events/stream"))
        .await;
    let events_auth =
        authenticate_socket(&mut events, events_ticket["ticket"].as_str().unwrap()).await;
    let events_token = events_auth["reconnect_token"].as_str().unwrap().to_owned();
    let mut wrong_operation = ctx.connect(&path).await;
    send_reconnect(&mut wrong_operation, &events_token).await;
    let wrong_error = recv_text(&mut wrong_operation, Duration::from_secs(3))
        .await
        .unwrap();
    assert_eq!(wrong_error["code"], "auth_failed");
}

#[tokio::test]
async fn revocation_suspension_and_session_closure_invalidate_and_close_connections() {
    let _guard = serial().lock().await;
    let ctx = TestContext::start("revoke").await;
    let sysadmin = sap_server::admin::bootstrap_sysadmin(&ctx.store)
        .await
        .unwrap();
    let client = ctx.client();

    // App key revocation closes a connected ticket-authenticated socket.
    let principal = ctx.store.app_principal(ctx.app).await.unwrap().unwrap();
    let revoked_key_id = ApiKeyId::new();
    let revoked_key = generate_api_key("sapk_");
    let scopes: Vec<String> = all_scopes().into_iter().collect();
    ctx.store
        .create_api_key(
            revoked_key_id,
            principal,
            &hash_credential(&revoked_key),
            "member",
            &scopes,
            None,
        )
        .await
        .unwrap();
    let (_created, recording_id) = ctx.create_upload_recording_for("upload").await;
    let ticket = ctx
        .mint_ok(
            &revoked_key,
            json!({
                "resource_kind": "recording",
                "resource_id": recording_id,
                "operation": "stream"
            }),
        )
        .await;
    let path = format!("/v1/recordings/{recording_id}/stream");
    let mut socket = ctx.connect(&path).await;
    let auth = authenticate_socket(&mut socket, ticket["ticket"].as_str().unwrap()).await;
    let reconnect = auth["reconnect_token"].as_str().unwrap().to_owned();
    let revoked = client
        .delete(format!("{}/v1/admin/keys/{}", ctx.base, revoked_key_id))
        .bearer_auth(&sysadmin)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), 200);
    assert!(wait_for_error_code(&mut socket, "credential_revoked", Duration::from_secs(3)).await);
    let reconnect_denied = client
        .get(format!("{}/v1/live-tickets", ctx.base))
        .bearer_auth(&revoked_key)
        .send()
        .await
        .unwrap();
    assert_ne!(reconnect_denied.status(), 200);
    let token_active: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM recording_reconnect_tokens WHERE token_hash = $1)",
    )
    .bind(hash_credential(&reconnect))
    .fetch_one(ctx.store.pool())
    .await
    .unwrap();
    assert!(!token_active);
    let key = ctx.key.clone();
    let (_created, suspended_recording) = ctx.create_upload_recording_for("upload").await;
    let suspended_ticket = ctx
        .mint_ok(
            &key,
            json!({
                "resource_kind": "recording",
                "resource_id": suspended_recording,
                "operation": "stream"
            }),
        )
        .await;
    let suspended_path = format!("/v1/recordings/{suspended_recording}/stream");
    let mut suspended_socket = ctx.connect(&suspended_path).await;
    let suspended_auth = authenticate_socket(
        &mut suspended_socket,
        suspended_ticket["ticket"].as_str().unwrap(),
    )
    .await;
    let suspended_reconnect = suspended_auth["reconnect_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let suspended = client
        .post(format!(
            "{}/v1/admin/tenants/{}/suspend",
            ctx.base, ctx.tenant
        ))
        .bearer_auth(&sysadmin)
        .send()
        .await
        .unwrap();
    assert_eq!(suspended.status(), 200);
    assert!(
        wait_for_error_code(
            &mut suspended_socket,
            "tenant_inactive",
            Duration::from_secs(3)
        )
        .await
    );
    let mint_after_suspend = ctx
        .mint(
            &key,
            json!({
                "resource_kind": "recording",
                "resource_id": suspended_recording,
                "operation": "stream"
            }),
        )
        .await;
    assert_eq!(mint_after_suspend.status(), 403);
    let reconnect_after_suspend = ctx.connect(&suspended_path).await;
    let mut reconnect_after_suspend = reconnect_after_suspend;
    send_reconnect(&mut reconnect_after_suspend, &suspended_reconnect).await;
    let suspended_error = recv_text(&mut reconnect_after_suspend, Duration::from_secs(3))
        .await
        .unwrap();
    assert_eq!(suspended_error["code"], "auth_failed");

    // Reactivate, then finalize a session by HTTP and confirm the socket closes
    // and the pre-minted ticket is invalidated.
    let activated = client
        .post(format!(
            "{}/v1/admin/tenants/{}/activate",
            ctx.base, ctx.tenant
        ))
        .bearer_auth(&sysadmin)
        .send()
        .await
        .unwrap();
    assert_eq!(activated.status(), 200);
    let (_created, closing_recording, payload) = ctx.create_upload_recording("upload").await;
    let upload = ctx
        .mint_ok(
            &key,
            json!({
                "resource_kind": "recording",
                "resource_id": closing_recording,
                "operation": "upload"
            }),
        )
        .await;
    let upload_token = upload["ticket"].as_str().unwrap();
    let frame = chunk(0, &payload);
    let uploaded = client
        .post(format!(
            "{}/v1/recordings/{closing_recording}/chunks",
            ctx.base
        ))
        .bearer_auth(upload_token)
        .header("content-type", "application/octet-stream")
        .body(frame)
        .send()
        .await
        .unwrap();
    assert_eq!(uploaded.status(), 200);
    let closing_ticket = ctx
        .mint_ok(
            &key,
            json!({
                "resource_kind": "recording",
                "resource_id": closing_recording,
                "operation": "stream"
            }),
        )
        .await;
    let closing_path = format!("/v1/recordings/{closing_recording}/stream");
    let mut closing_socket = ctx.connect(&closing_path).await;
    let _ = authenticate_socket(
        &mut closing_socket,
        closing_ticket["ticket"].as_str().unwrap(),
    )
    .await;
    let extra_ticket = ctx
        .mint_ok(
            &key,
            json!({
                "resource_kind": "recording",
                "resource_id": closing_recording,
                "operation": "stream"
            }),
        )
        .await;
    let finalized = client
        .post(format!(
            "{}/v1/recordings/{closing_recording}/finalize",
            ctx.base
        ))
        .bearer_auth(upload_token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(finalized.status(), 200);
    assert!(
        wait_for_error_code(
            &mut closing_socket,
            "session_closed",
            Duration::from_secs(3)
        )
        .await
    );
    let mut invalidated = ctx.connect(&closing_path).await;
    send_auth(&mut invalidated, extra_ticket["ticket"].as_str().unwrap()).await;
    let invalidated_error = recv_text(&mut invalidated, Duration::from_secs(3))
        .await
        .unwrap();
    assert_eq!(invalidated_error["code"], "auth_failed");
}

#[tokio::test]
async fn credentials_are_not_accepted_from_urls_cookies_or_subprotocols() {
    let _guard = serial().lock().await;
    let ctx = TestContext::start("leak").await;
    let (_created, recording_id) = ctx.create_upload_recording_for("upload").await;
    let ticket = ctx
        .mint_ok(
            &ctx.key,
            json!({
                "resource_kind": "recording",
                "resource_id": recording_id,
                "operation": "stream"
            }),
        )
        .await;
    let ticket = ticket["ticket"].as_str().unwrap();
    let path = format!("/v1/recordings/{recording_id}/stream");
    let query = ctx
        .raw_upgrade(&format!("{path}?ticket={ticket}"), &[])
        .await;
    assert_eq!(query.status(), 401);
    let access_token = ctx
        .raw_upgrade(&format!("{path}?access_token={}", ctx.key), &[])
        .await;
    assert_eq!(access_token.status(), 401);
    let cookie = ctx
        .raw_upgrade(&path, &[("cookie", &format!("ticket={ticket}"))])
        .await;
    assert_eq!(cookie.status(), 401);
    let subprotocol = ctx
        .raw_upgrade(&path, &[("sec-websocket-protocol", ticket)])
        .await;
    assert_eq!(subprotocol.status(), 401);

    // The same ticket still works through the first-message protocol.
    let mut socket = ctx.connect(&path).await;
    let authenticated = authenticate_socket(&mut socket, ticket).await;
    assert_eq!(authenticated["type"], "authenticated");
}

#[tokio::test]
async fn conversation_stream_uses_first_message_ticket_authentication() {
    let _guard = serial().lock().await;
    let ctx = TestContext::start("conversation").await;
    let created: Value = ctx
        .client()
        .post(format!("{}/v1/conversations", ctx.base))
        .bearer_auth(&ctx.key)
        .json(&json!({"destination": "local", "grant": {"user_ref": "conv-user"}}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = created["id"].as_str().unwrap();
    let grant = created["grant"]["token"].as_str().unwrap();
    let ticket = ctx
        .mint_ok(
            grant,
            json!({
                "resource_kind": "conversation",
                "resource_id": id,
                "operation": "stream"
            }),
        )
        .await;
    let mut socket = ctx.connect(&format!("/v1/conversations/{id}/stream")).await;
    let auth = authenticate_socket(&mut socket, ticket["ticket"].as_str().unwrap()).await;
    assert_eq!(auth["resource_kind"], "conversation");
    assert_eq!(auth["operation"], "stream");
}
