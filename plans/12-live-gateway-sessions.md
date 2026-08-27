# Phase 12: Live Gateway — Session Lifecycle, WebSocket, Dual-Tee Recording

**Goal**: Build `live-gateway` with session creation, WebSocket attach/detach with query-param auth, session state machine in Redis, and dual-tee audio recording with chunk reordering. No ASR processing (Phase 13).

**Dependencies**: Phase 01 (`sap-live-core` crate with chunk frame format, `sap-auth` crate for token mint/validate), Redis + shared volume from Phase 03.

**Estimated time**: 5-7 hours (five tasks; WebSocket + chunk reordering is the heavy Task 3).

---

## Architecture Flow (this phase)

```
POST /v1/live-sessions
  json (all optional): {
      rolling_correction: {...} | null,
      progressive_offline_quality: bool | null      # Phase 25 (addendum §3); default false
  }
    → validate: progressive_offline_quality == true AND rolling_correction.enabled == true
      → 400 (mutually exclusive — addendum §3: enabling both isn't a coherent combination,
        one targets lighter correction, the other full replacement of the same segments)
    → mint SessionId (UUID v4)
    → store session state in Redis hash: session:{id}
        fields: state, created_at, config (rolling_correction + progressive_offline_quality JSON)
    → mint access_token + refresh_token via sap-auth
    → return { session_id, access_token, refresh_token, expiry times }

GET /v1/live-sessions/{session_id}
    → return session metadata (state, created_at, recording_size if any)

wss://.../v1/live-sessions/{session_id}/stream?access_token=...
    → validate access_token via sap-auth (query param because browser
      WebSocket API cannot set headers — PRD §15.3)
    → 401 before upgrade if token invalid/expired
    → on valid token: upgrade to WebSocket
    → register connection in session's connection set
    → server → client: { "type": "ack", "watermark": <highest contiguous seq> }

client → server: binary chunks framed per sap-live-core chunk format
    → each chunk: sequence_index, payload_length, flags, payload
    → dual-tee (concurrent):
        1. Recorder: insert chunk into BTreeMap<sequence_index, payload>,
           flush contiguous runs to shared volume at
           /data/audio/live/{session_id}/recording.raw,
           skip duplicates, send ack with updated watermark
        2. (Phase 13) Forward chunk to streaming ASR backend

on last WebSocket disconnect:
    → transition session state open → closed

Session states: open → closed → (awaiting_close_and_process, Phase 14) → (expired, Phase 14)
```

---

## Service Structure (this phase produces)

```
services/live-gateway/
├── Cargo.toml
├── src/
│   ├── main.rs               # axum server bootstrap, Redis pool, shared volume root
│   ├── routes.rs              # POST /v1/live-sessions, GET /v1/live-sessions/{id}
│   ├── session.rs             # SessionId (UUID v4), RollingCorrectionConfig, SessionState enum
│   ├── ws.rs                  # WebSocket upgrade, connection tracking, token extraction
│   ├── auth.rs                # Token validation via sap-auth (Bearer-like, query param)
│   ├── chunk_handler.rs       # Chunk frame parsing per sap-live-core, sequence tracking
│   ├── recorder.rs            # SessionRecorder: BTreeMap reorder, shared-volume flush, watermarks
│   └── state_machine.rs       # Open → Closed → (future) → Expired transitions, Redis WATCH/MULTI

tests/e2e/
└── live_gateway_sessions.rs   # Full lifecycle: create → websocket → chunks → recording → close
```

---

## Task Dependency Graph

```
Task 1 (HTTP session API) ────┐
                              ├── Task 2 (WebSocket + auth)
                              │      │
Task 3 (chunk receive + tee) ─┘      │
                                     ├── Task 4 (state machine)
                                     │      │
                                     └──────┴── Task 5 (E2E integration test)
```

Tasks 1 and 3 are parallelizable (different source files, no code dependency aside from types in `session.rs`).
Task 2 depends on Task 1 (needs session types + Redis key layout).
Task 4 depends on Tasks 1 + 2 + 3 (needs HTTP API + WS connection tracking + recording lifecycle).
Task 5 depends on all four (full integration surface).

---

## Detailed Tasks

### Task 1: HTTP API for session creation + token minting

**WHERE**: `services/live-gateway/src/main.rs`, `services/live-gateway/src/routes.rs`, `services/live-gateway/src/session.rs`, `services/live-gateway/Cargo.toml`

**HOW** (TDD — write integration test first):

#### Cargo.toml

```toml
[package]
name = "live-gateway"
version = "0.1.0"
edition = "2024"

[dependencies]
tokio = { workspace = true, features = ["full"] }
axum = { workspace = true }
serde = { workspace = true }
serde_json = { workspace = true }
redis = { workspace = true }
uuid = { workspace = true, features = ["v4"] }
chrono = { workspace = true, features = ["serde"] }
tokio-tungstenite = "0.24"
futures-util = "0.3"
tower-http = { workspace = true, features = ["cors", "trace"] }
tracing = { workspace = true }
tracing-subscriber = { workspace = true }
anyhow = { workspace = true }
sap-core = { path = "../../crates/sap-core" }
sap-live-core = { path = "../../crates/sap-live-core" }
sap-auth = { path = "../../crates/sap-auth" }
sap-redis = { path = "../../crates/sap-redis" }
```

#### session.rs — Domain types

```rust
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A live transcription session identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionId(pub Uuid);

impl SessionId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

/// Rolling correction configuration per PRD §12.1.
/// Validated at session creation. Mutually exclusive mode params.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct RollingCorrectionConfig {
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<RollingCorrectionMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_lifetime_seconds: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_count: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RollingCorrectionMode {
    WindowLifetime,
    TurnCount,
}

impl RollingCorrectionConfig {
    /// Validate per PRD §12.1 constraints.
    /// Returns Ok(()) or an error string suitable for 400 response.
    pub fn validate(&self) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        let mode = self.mode.as_ref().ok_or_else(|| {
            "rolling_correction.mode is required when enabled=true".to_string()
        })?;
        match mode {
            RollingCorrectionMode::WindowLifetime => {
                if self.turn_count.is_some() {
                    return Err(
                        "rolling_correction: window_lifetime and turn_count are mutually exclusive"
                            .to_string(),
                    );
                }
                let window = self.window_lifetime_seconds.ok_or_else(|| {
                    "rolling_correction.window_lifetime_seconds is required for window_lifetime mode".to_string()
                })?;
                if !(15..=900).contains(&window) {
                    return Err(format!(
                        "rolling_correction.window_lifetime_seconds must be in [15, 900], got {}",
                        window
                    ));
                }
            }
            RollingCorrectionMode::TurnCount => {
                if self.window_lifetime_seconds.is_some() {
                    return Err(
                        "rolling_correction: window_lifetime and turn_count are mutually exclusive"
                            .to_string(),
                    );
                }
                let count = self.turn_count.ok_or_else(|| {
                    "rolling_correction.turn_count is required for turn_count mode".to_string()
                })?;
                if !(5..=50).contains(&count) {
                    return Err(format!(
                        "rolling_correction.turn_count must be in [5, 50], got {}",
                        count
                    ));
                }
            }
        }
        Ok(())
    }
}

impl Default for RollingCorrectionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: None,
            window_lifetime_seconds: None,
            turn_count: None,
        }
    }
}

/// Session state enum. Only open and closed are built in Phase 12.
/// AwaitingCloseAndProcess and Expired are reserved for Phases 14 + expiry sweep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Open,
    Closed,
    #[serde(rename = "awaiting_close_and_process")]
    AwaitingCloseAndProcess,
    Expired,
}

/// Redis hash representation of a live session.
/// Key: `session:{session_id}`
/// Fields stored in a Redis hash.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRecord {
    pub session_id: SessionId,
    pub state: SessionState,
    pub created_at: DateTime<Utc>,
    pub access_token_hash: String,
    pub config: RollingCorrectionConfig,
}
```

#### routes.rs — HTTP handlers

```rust
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::session::{RollingCorrectionConfig, SessionId, SessionRecord, SessionState};
use crate::AppState;

// ── Request types ──────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct CreateSessionRequest {
    #[serde(default)]
    pub rolling_correction: RollingCorrectionConfig,
    /// Phase 25 (addendum §3): offline-quality progressive delivery mode.
    /// Mutually exclusive with `rolling_correction.enabled == true`.
    #[serde(default)]
    pub progressive_offline_quality: bool,
}

// ── Response types ─────────────────────────────────────────────

#[derive(Debug, Serialize)]
pub struct CreateSessionResponse {
    pub session_id: SessionId,
    pub access_token: String,
    pub access_token_expires_at: String, // ISO 8601
    pub refresh_token: String,
    pub refresh_token_expires_at: String, // ISO 8601
}

#[derive(Debug, Serialize)]
pub struct SessionMetadataResponse {
    pub session_id: SessionId,
    pub state: SessionState,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recording_size_bytes: Option<u64>,
}

// ── Handlers ───────────────────────────────────────────────────

/// POST /v1/live-sessions
///
/// Creates a new live transcription session. Accepts optional rolling_correction config.
/// Validates config per PRD §12.1. Stores session state in Redis. Mints access + refresh
/// tokens via sap-auth.
pub async fn create_session(
    State(state): State<AppState>,
    Json(req): Json<CreateSessionRequest>,
) -> impl IntoResponse {
    // Validate rolling_correction config
    if let Err(err) = req.rolling_correction.validate() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": err })),
        );
    }

    // Phase 25 (addendum §3): progressive_offline_quality is mutually exclusive with
    // rolling_correction — enabling both isn't a coherent combination.
    if req.progressive_offline_quality && req.rolling_correction.enabled {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "progressive_offline_quality and rolling_correction are mutually exclusive"
            })),
        );
    }

    let session_id = SessionId::new();

    // Mint tokens via sap-auth (scoped to this session)
    let (access_token, refresh_token) = match state
        .auth
        .mint_live_session_tokens(session_id.0)
        .await
    {
        Ok(tokens) => tokens,
        Err(e) => {
            tracing::error!(?e, "Failed to mint tokens for session");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "token_mint_failed" })),
            );
        }
    };

    // Store session state in Redis
    let record = SessionRecord {
        session_id,
        state: SessionState::Open,
        created_at: chrono::Utc::now(),
        access_token_hash: blake3::hash(access_token.as_bytes()).to_hex().to_string(),
        config: req.rolling_correction,
    };

    if let Err(e) = state.redis.store_session(&record).await {
        tracing::error!(?e, "Failed to store session in Redis");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "session_store_failed" })),
        );
    }

    (
        StatusCode::CREATED,
        Json(serde_json::json!(CreateSessionResponse {
            session_id,
            access_token: access_token.value,
            access_token_expires_at: access_token.expires_at.to_rfc3339(),
            refresh_token: refresh_token.value,
            refresh_token_expires_at: refresh_token.expires_at.to_rfc3339(),
        })),
    )
}

/// GET /v1/live-sessions/{id}
///
/// Returns session metadata. Used by clients and admin dashboard to inspect session state.
pub async fn get_session(
    State(state): State<AppState>,
    Path(session_id): Path<Uuid>,
) -> impl IntoResponse {
    let sid = SessionId(session_id);
    match state.redis.load_session(&sid).await {
        Ok(Some(record)) => (
            StatusCode::OK,
            Json(serde_json::json!(SessionMetadataResponse {
                session_id: record.session_id,
                state: record.state,
                created_at: record.created_at.to_rfc3339(),
                recording_size_bytes: state
                    .recording_size(&sid)
                    .await
                    .ok(),
            })),
        ),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "session_not_found" })),
        ),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "redis_error" })),
        ),
    }
}
```

#### Tests

- `POST /v1/live-sessions` with no body → 201, tokens returned, session in Redis with state=open
- `POST /v1/live-sessions` with `rolling_correction: { enabled: true, mode: "window_lifetime", window_lifetime_seconds: 30 }` → 201
- `POST /v1/live-sessions` with `rollling_correction: { enabled: true, mode: "window_lifetime", turn_count: 10 }` → 400 (mutually exclusive)
- `POST /v1/live-sessions` with `rolling_correction: { enabled: true, mode: "window_lifetime", window_lifetime_seconds: 5 }` → 400 (below 15)
- `POST /v1/live-sessions` with `rolling_correction: { enabled: true, mode: "window_lifetime", window_lifetime_seconds: 1000 }` → 400 (above 900)
- `POST /v1/live-sessions` with `rolling_correction: { enabled: true, mode: "turn_count", turn_count: 3 }` → 400 (below 5)
- `POST /v1/live-sessions` with `rolling_correction: { enabled: true, mode: "turn_count", turn_count: 60 }` → 400 (above 50)
- `POST /v1/live-sessions` with `rolling_correction: { enabled: true, mode: "turn_count" }` (no turn_count) → 400
- `GET /v1/live-sessions/{id}` with valid session → 200, returns metadata
- `GET /v1/live-sessions/{id}` with nonexistent id → 404
- `POST /v1/live-sessions` with `progressive_offline_quality: true` (no rolling_correction) → 201, flag persisted in session config
- `POST /v1/live-sessions` with `progressive_offline_quality: true` AND `rolling_correction: { enabled: true, ... }` → 400 (mutually exclusive — addendum §3)

**Category**: `ultrabrain` | **Skills**: [`programming`]

**Verify**: `cargo test -p live-gateway` — all session creation + config validation + token minting scenarios pass

---

### Task 2: WebSocket upgrade with query-param authentication

**WHERE**: `services/live-gateway/src/ws.rs`, `services/live-gateway/src/auth.rs`

**HOW** (TDD):

#### auth.rs — Token extraction and validation

```rust
use sap_auth::{AccessToken, TokenValidator};

/// Extract access_token from WebSocket query parameter.
/// Browsers cannot set custom headers on WebSocket handshake (PRD §15.3),
/// so the token is passed as a query param.
pub fn extract_token_from_query(query: Option<&str>) -> Result<String, WsAuthError> {
    let query = query.unwrap_or("");
    for pair in query.split('&') {
        let mut parts = pair.splitn(2, '=');
        if parts.next() == Some("access_token") {
            return Ok(parts
                .next()
                .ok_or(WsAuthError::MissingToken)?
                .to_string());
        }
    }
    Err(WsAuthError::MissingToken)
}

#[derive(Debug, thiserror::Error)]
pub enum WsAuthError {
    #[error("access_token query parameter missing")]
    MissingToken,
    #[error("access_token invalid or expired")]
    InvalidToken,
    #[error("session not found for token")]
    SessionNotFound,
}

/// Validate the access token against sap-auth and verify the session exists in Redis.
pub async fn validate_ws_token(
    token_str: &str,
    validator: &TokenValidator,
    redis: &dyn SessionStore,
) -> Result<(SessionId, AccessToken), WsAuthError> {
    let token = validator
        .validate_access_token(token_str)
        .await
        .map_err(|_| WsAuthError::InvalidToken)?;

    let session_id = token
        .session_id()
        .ok_or(WsAuthError::SessionNotFound)?;

    // Verify session exists and is in a state that allows WebSocket connections
    let record = redis
        .load_session(&SessionId(session_id))
        .await
        .map_err(|_| WsAuthError::SessionNotFound)?
        .ok_or(WsAuthError::SessionNotFound)?;

    if record.state != SessionState::Open {
        return Err(WsAuthError::InvalidToken);
    }

    Ok((SessionId(session_id), token))
}
```

#### ws.rs — WebSocket upgrade handler

```rust
use axum::{
    extract::{
        ws::{Message, WebSocket},
        ConnectInfo, Path, Query, State, WebSocketUpgrade,
    },
    http::StatusCode,
    response::IntoResponse,
};
use futures_util::{SinkExt, StreamExt};
use std::{collections::HashMap, net::SocketAddr, sync::Arc};
use tokio::sync::RwLock;
use uuid::Uuid;

use crate::auth::{extract_token_from_query, validate_ws_token, WsAuthError};
use crate::session::SessionId;
use crate::AppState;

/// Connection set tracking. Keyed by SessionId; each session can have
/// multiple concurrent WebSocket connections (PRD §4.4 future support).
/// For Phase 12, there is typically one connection per session.
pub type ConnectionSet = Arc<RwLock<HashMap<SessionId, Vec<tokio::sync::mpsc::UnboundedSender<WsEvent>>>>>;

#[derive(Debug, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsEvent {
    Ack { watermark: u32 },
}

/// WebSocket upgrade handler for GET /v1/live-sessions/{session_id}/stream
///
/// 1. Extracts access_token from query parameter
/// 2. Validates token via sap-auth
/// 3. On invalid/expired: 401 before upgrade
/// 4. On valid: upgrade to WebSocket, register in connection set
pub async fn ws_stream_handler(
    ws: WebSocketUpgrade,
    Path(session_id): Path<Uuid>,
    Query(params): Query<HashMap<String, String>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let query_str = params
        .get("access_token")
        .map(|t| format!("access_token={}", t));

    // Extract and validate the token
    let token_str = match query_str
        .as_deref()
        .map(|q| extract_token_from_query(Some(q)))
    {
        Some(Ok(t)) => t,
        Some(Err(_)) | None => {
            return Err((
                StatusCode::UNAUTHORIZED,
                "access_token query parameter missing",
            )
                .into_response());
        }
    };

    let (validated_session_id, _token) = match validate_ws_token(
        &token_str,
        &state.token_validator,
        state.redis.as_ref(),
    )
    .await
    {
        Ok(result) => result,
        Err(WsAuthError::InvalidToken) => {
            return Err((
                StatusCode::UNAUTHORIZED,
                "access_token invalid or expired",
            )
                .into_response());
        }
        Err(WsAuthError::SessionNotFound) => {
            return Err((
                StatusCode::NOT_FOUND,
                "session not found for token",
            )
                .into_response());
        }
        Err(e) => {
            tracing::error!(?e, "Unexpected auth error during WS upgrade");
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal auth error",
            )
                .into_response());
        }
    };

    tracing::info!(?session_id, %addr, "WebSocket connection established");

    // Upgrade and register the connection
    ws.on_upgrade(move |socket| {
        handle_ws_connection(socket, session_id, validated_session_id, state)
    })
}

async fn handle_ws_connection(
    socket: WebSocket,
    raw_session_id: Uuid,
    validated_session_id: SessionId,
    state: AppState,
) {
    // Ensure the path param session_id matches the token's session_id
    if SessionId(raw_session_id) != validated_session_id {
        tracing::warn!(
            ?raw_session_id,
            ?validated_session_id,
            "Session ID mismatch between path and token"
        );
        return;
    }

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<WsEvent>();

    // Register in connection set
    {
        let mut connections = state.connections.write().await;
        connections
            .entry(validated_session_id)
            .or_default()
            .push(tx);
    }

    let (mut ws_sender, mut ws_receiver) = socket.split();

    // Spawn task to forward events to the WebSocket
    let send_task = tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            let json = serde_json::to_string(&event).unwrap();
            if ws_sender.send(Message::Text(json.into())).await.is_err() {
                break;
            }
        }
    });

    // Read binary chunks from the WebSocket client
    while let Some(msg) = ws_receiver.next().await {
        match msg {
            Ok(Message::Binary(data)) => {
                // Handled by chunk_handler (Task 3)
                state
                    .chunk_handler
                    .handle_chunk(validated_session_id, data.to_vec())
                    .await;
            }
            Ok(Message::Close(_)) => break,
            Ok(Message::Ping(p)) => {
                let _ = ws_sender.send(Message::Pong(p)).await;
            }
            Err(e) => {
                tracing::error!(?e, "WebSocket error");
                break;
            }
            _ => {}
        }
    }

    // Cleanup on disconnect
    send_task.abort();

    let connection_count = {
        let mut connections = state.connections.write().await;
        if let Some(vec) = connections.get_mut(&validated_session_id) {
            vec.retain(|tx| !tx.is_closed());
            vec.len()
        } else {
            0
        }
    };

    // If no more connections, transition session to Closed
    if connection_count == 0 {
        state
            .state_machine
            .transition_to_closed(validated_session_id)
            .await;
    }
}
```

#### Tests

- WebSocket upgrade with valid access_token in query param → 101 Switching Protocols
- WebSocket upgrade with expired token → 401 before upgrade
- WebSocket upgrade with no access_token → 401 before upgrade
- WebSocket upgrade with invalid (tampered) token → 401 before upgrade
- WebSocket upgrade with valid token but wrong session_id in path → connection closed after upgrade
- Two WebSocket connections to same session → both registered, connection count = 2
- Disconnect of one of two connections → connection count = 1, session stays Open
- Disconnect of all connections → session transitions to Closed

**Category**: `ultrabrain` | **Skills**: [`programming`, `security-review`]

**Verify**: `cargo test -p live-gateway` — all WebSocket auth + upgrade + connection tracking scenarios pass

---

### Task 3: Chunk reception + dual-tee recording with reordering

**WHERE**: `services/live-gateway/src/chunk_handler.rs`, `services/live-gateway/src/recorder.rs`

**HOW** (TDD):

#### chunk_handler.rs — Frame parsing and dispatch

```rust
use sap_live_core::chunk::{parse_frame, ChunkFrame};
use std::collections::BTreeMap;
use tokio::sync::RwLock;

/// Per-session chunk state for in-order tracking.
#[derive(Debug, Default)]
pub struct ChunkState {
    /// Chunks pending reorder, keyed by sequence_index.
    pub pending: BTreeMap<u32, Vec<u8>>,
    /// Highest contiguous sequence_index that has been flushed to the recorder.
    pub watermark: u32,
}

pub struct ChunkHandler {
    /// Per-session reorder buffers. Shared with recorder for watermark updates.
    pub states: RwLock<HashMap<SessionId, ChunkState>>,
    pub recorder: Arc<SessionRecorder>,
    pub connections: ConnectionSet,
}

impl ChunkHandler {
    /// Process an incoming binary WebSocket message.
    ///
    /// 1. Parse the chunk frame (sequence_index, payload_length, flags, payload)
    ///    per sap-live-core::chunk::parse_frame().
    /// 2. Insert into session's pending BTreeMap at sequence_index.
    ///    If sequence_index is a duplicate: skip (idempotent).
    /// 3. If the chunk has end_of_stream flag: finalize the recording.
    /// 4. Compute new watermark (highest contiguous sequence_index flushed).
    /// 5. Broadcast ack event to all WebSocket connections for this session.
    pub async fn handle_chunk(&self, session_id: SessionId, raw: Vec<u8>) {
        let frame = match parse_frame(&raw) {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!(?session_id, ?e, "Failed to parse chunk frame");
                return;
            }
        };

        let mut states = self.states.write().await;
        let state = states.entry(session_id).or_default();

        // Idempotent duplicate handling
        if state.pending.contains_key(&frame.sequence_index) {
            tracing::debug!(
                ?session_id,
                seq = frame.sequence_index,
                "Duplicate chunk, skipping"
            );
            return;
        }

        state
            .pending
            .insert(frame.sequence_index, frame.payload.clone());

        // Flush contiguous chunks to the recorder
        let prev_watermark = state.watermark;
        while let Some((&seq, payload)) = state.pending.first_key_value() {
            if seq == state.watermark {
                self.recorder
                    .append_chunk(session_id, seq, payload.clone())
                    .await;
                state.pending.remove(&seq);
                state.watermark = seq + 1;
            } else {
                break;
            }
        }

        // Handle end_of_stream flag
        if frame.flags.end_of_stream() {
            self.recorder.finalize_recording(session_id).await;
        }

        // Broadcast ack if watermark advanced
        if state.watermark > prev_watermark {
            self.broadcast_ack(session_id, state.watermark).await;
        }
    }

    async fn broadcast_ack(&self, session_id: SessionId, watermark: u32) {
        if let Some(senders) = self.connections.read().await.get(&session_id) {
            let event = WsEvent::Ack { watermark };
            for tx in senders {
                let _ = tx.send(event.clone());
            }
        }
    }
}
```

#### recorder.rs — Shared-volume recording with reordering

```rust
use std::path::PathBuf;
use tokio::fs::{File, OpenOptions};
use tokio::io::AsyncWriteExt;
use tokio::sync::RwLock;

/// Manages per-session recording files on the shared audio volume.
///
/// Recording path: /data/audio/live/{session_id}/recording.raw
///
/// Chunks are appended in sequence_index order (reordered by ChunkHandler).
/// The Recorder trusts that chunks arrive ordered from the handler; it does not
/// reorder itself. Its job is file I/O: open, append, close, size query.
pub struct SessionRecorder {
    shared_volume_root: PathBuf,
    /// Open file handles per active session.
    files: RwLock<HashMap<SessionId, File>>,
}

impl SessionRecorder {
    pub fn new(shared_volume_root: PathBuf) -> Self {
        Self {
            shared_volume_root,
            files: RwLock::new(HashMap::new()),
        }
    }

    fn recording_path(&self, session_id: SessionId) -> PathBuf {
        self.shared_volume_root
            .join("live")
            .join(session_id.0.to_string())
            .join("recording.raw")
    }

    /// Append a single chunk to the session's recording file.
    /// The file is created on first append if it doesn't exist.
    pub async fn append_chunk(&self, session_id: SessionId, seq: u32, payload: Vec<u8>) {
        let mut files = self.files.write().await;

        let file = if let Some(f) = files.get_mut(&session_id) {
            f
        } else {
            let path = self.recording_path(session_id);
            if let Some(parent) = path.parent() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .expect("Failed to create recording directory");
            }
            let f = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .await
                .expect("Failed to open recording file");
            files.insert(session_id, f);
            files.get_mut(&session_id).unwrap()
        };

        file.write_all(&payload)
            .await
            .expect("Failed to write chunk to recording");
        file.flush().await.expect("Failed to flush recording");
    }

    /// Close the recording file and mark the session recording as complete.
    /// Called when end_of_stream flag is received or when session closes.
    pub async fn finalize_recording(&self, session_id: SessionId) {
        let mut files = self.files.write().await;
        if let Some(mut file) = files.remove(&session_id) {
            file.flush().await.ok();
            drop(file); // close
        }
    }

    /// Get the current recording file size in bytes, if it exists.
    pub async fn recording_size(&self, session_id: SessionId) -> Option<u64> {
        let path = self.recording_path(session_id);
        match tokio::fs::metadata(&path).await {
            Ok(meta) => Some(meta.len()),
            Err(_) => None,
        }
    }
}
```

#### Test strategy for chunk_handler + recorder

Each test creates an in-memory fake recorder that captures written chunks in order. This avoids filesystem dependency in unit tests and makes assertions on reorder behavior deterministic.

**Unit tests (chunk_handler.rs):**

- `test_chunks_in_order` — Send chunks seq 0,1,2,3,4 → all immediately flushed to recorder, watermark = 5
- `test_chunks_out_of_order` — Send chunks seq 0,2,4,1,3 → recorder receives in order [0,1,2,3,4], watermark = 5
- `test_chunks_out_of_order_with_gap` — Send seq 0,1,3 → recorder receives [0,1], watermark = 2, chunk 3 held in pending
- `test_duplicate_chunk_idempotent` — Send seq 0,1,1,2 → recorder receives [0,1,2] exactly once, no error
- `test_watermark_ack_sent` — After flushing seq 0-4, verify ack event broadcast with watermark=5
- `test_watermark_no_ack_when_unchanged` — Sending only seq 3 (gap) does not produce ack
- `test_end_of_stream_closes_recording` — Send chunk with end_of_stream flag → recorder.finalize called
- `test_gap_filled_triggers_flush` — Pending seq 3, send seq 2 → contiguous 2-3 flushed, watermark advances past 3

**Recorder unit tests (recorder.rs):**

- `test_recording_file_created_on_first_write` — append → file exists at expected path
- `test_chunks_appended_in_order` — append [a,b,c] → file content = concat([a,b,c])
- `test_finalize_closes_file` — append, finalize → subsequent append fails or creates new file
- `test_recording_size_returns_correct_bytes` — append N bytes → size = N
- `test_recording_size_none_for_nonexistent` — no writes → size = None

**Category**: `ultrabrain` | **Skills**: [`programming`]

**Verify**: `cargo test -p live-gateway` — all chunk reordering + recording + watermark scenarios pass

---

### Task 4: Session state machine

**WHERE**: `services/live-gateway/src/state_machine.rs`

**HOW** (TDD):

#### State machine definition

```rust
use redis::AsyncCommands;
use crate::session::{SessionId, SessionState, SessionRecord};

/// Session state machine with atomic Redis transitions.
///
/// Valid transitions (Phase 12):
///   POST /v1/live-sessions     → Open
///   Last WS disconnect         → Closed (Open → Closed)
///
/// Future transitions (Phases 14+):
///   submit-for-processing while Open  → AwaitingCloseAndProcess
///   submit-for-processing while Closed → enqueue job immediately
///   TTL sweep                          → Closed → Expired
pub struct SessionStateMachine {
    redis: redis::aio::MultiplexedConnection,
}

impl SessionStateMachine {
    pub fn new(redis: redis::aio::MultiplexedConnection) -> Self {
        Self { redis }
    }

    fn session_key(session_id: SessionId) -> String {
        format!("session:{}", session_id.0)
    }

    /// Transition a session from Open to Closed.
    /// Uses Redis WATCH/MULTI for atomicity: ensures no concurrent transition races.
    pub async fn transition_to_closed(&self, session_id: SessionId) -> Result<(), anyhow::Error> {
        let key = Self::session_key(session_id);

        // WATCH the key to detect concurrent modifications
        redis::cmd("WATCH").arg(&key).exec_async(&mut self.redis.clone()).await?;

        let current_state: Option<String> = self.redis.hget(&key, "state").await?;
        let current = match current_state.as_deref() {
            None => {
                redis::cmd("UNWATCH").exec_async(&mut self.redis.clone()).await?;
                anyhow::bail!("Session {} not found", session_id.0);
            }
            Some(s) => match s {
                "open" => SessionState::Open,
                "closed" => {
                    // Already closed — idempotent, no transition needed
                    redis::cmd("UNWATCH").exec_async(&mut self.redis.clone()).await?;
                    tracing::debug!(?session_id, "Session already closed");
                    return Ok(());
                }
                other => {
                    redis::cmd("UNWATCH").exec_async(&mut self.redis.clone()).await?;
                    anyhow::bail!(
                        "Cannot transition session {} from {} to closed",
                        session_id.0,
                        other
                    );
                }
            },
        };

        // MULTI/EXEC for atomic transition
        redis::cmd("MULTI").exec_async(&mut self.redis.clone()).await?;
        redis::cmd("HSET")
            .arg(&key)
            .arg("state")
            .arg("closed")
            .exec_async(&mut self.redis.clone())
            .await?;
        let result: Vec<String> = redis::cmd("EXEC")
            .exec_async(&mut self.redis.clone())
            .await?;

        if result.is_empty() {
            anyhow::bail!("Session {} was modified concurrently, transition aborted", session_id.0);
        }

        tracing::info!(?session_id, state = ?current, "Session transitioned to closed");
        Ok(())
    }

    /// Validate that a transition is legal given current state.
    pub fn is_valid_transition(from: SessionState, to: SessionState) -> bool {
        matches!(
            (from, to),
            (SessionState::Open, SessionState::Closed)
                | (SessionState::Open, SessionState::AwaitingCloseAndProcess)
                | (SessionState::Closed, SessionState::Expired)
                | (SessionState::AwaitingCloseAndProcess, SessionState::Closed)
                | (SessionState::AwaitingCloseAndProcess, SessionState::Expired)
        )
    }
}
```

#### Tests

- `test_open_to_closed` — transition from Open to Closed succeeds, Redis state updated
- `test_closed_idempotent` — transition to Closed when already Closed → no error, state unchanged
- `test_invalid_transition_from_closed` — attempted Closed → Open rejected
- `test_session_not_found` — transition to Closed on nonexistent session → error
- `test_concurrent_transition_race` — two goroutines attempt Open→Closed simultaneously, only one succeeds (Redis WATCH/MULTI)
- `test_is_valid_transition_known_pairs` — valid transition table returns true for all defined pairs
- `test_is_valid_transition_invalid_pairs` — returns false for (Expired, Open), (Closed, Open), etc.

**Category**: `ultrabrain` | **Skills**: [`programming`]

**Verify**: `cargo test -p live-gateway` — all state machine transitions + atomicity tests pass

---

### Task 5: E2E integration test

**WHERE**: `tests/e2e/live_gateway_sessions.rs`

**HOW**:

Full lifecycle integration test that spins `live-gateway` + Redis (via testcontainers or docker compose) and exercises the complete Phase 12 surface:

1. **Session creation**: `POST /v1/live-sessions` → 201, verify tokens returned, verify session in Redis with state=open
2. **Session metadata**: `GET /v1/live-sessions/{id}` → 200 with correct metadata, `GET` nonexistent → 404
3. **WebSocket connect**: Open WS with valid access_token → 101 upgrade, verify ack event received
4. **In-order chunks**: Send 10 binary chunks (seq 0-9, in order) over WS → verify ack watermarks advance 1-10, verify recording file on shared volume contains correctly concatenated payload
5. **Out-of-order chunks**: Send 10 chunks in shuffled order (seq 5,2,8,0,3,7,1,9,4,6) → verify final recording matches expected concatenation [payload0..payload9], verify watermarks bounce correctly as gaps fill
6. **Duplicate chunks**: Send chunks 0,1,1,2,2,3,4 → verify recording contains exactly [0,1,2,3,4] with no duplication
7. **end_of_stream**: Send final chunk with end_of_stream flag → verify recording file is closed (finalize called), final ack received
8. **Disconnect to close**: Close WebSocket connection → verify session state transitions to Closed
9. **Closed session metadata**: `GET /v1/live-sessions/{id}` after close → returns state=closed
10. **Invalid token**: Attempt WebSocket connect with expired/bad token → verify 401 response, no upgrade

```rust
// tests/e2e/live_gateway_sessions.rs

#[cfg(test)]
mod e2e {
    use super::*;
    use tokio::net::TcpStream;
    use tokio_tungstenite::{connect_async, tungstenite::Message};
    use futures_util::StreamExt;
    use testcontainers::{clients, images::redis::Redis};
    use serde_json::Value;

    // Spins redis container + live-gateway binary
    async fn setup() -> (clients::Cli, String) {
        let docker = clients::Cli::default();
        let redis_node = docker.run(Redis::default());
        let redis_port = redis_node.get_host_port_ipv4(6379);
        // start live-gateway with redis URL + temp shared volume dir
        let gateway_url = start_live_gateway(redis_port).await;
        (docker, gateway_url)
    }

    #[tokio::test]
    async fn test_full_session_lifecycle() {
        let (_docker, gateway_url) = setup().await;

        // 1. Create session
        let client = reqwest::Client::new();
        let resp = client
            .post(format!("{}/v1/live-sessions", gateway_url))
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();

        assert_eq!(resp.status(), 201);
        let body: Value = resp.json().await.unwrap();
        let session_id = body["session_id"].as_str().unwrap().to_string();
        let access_token = body["access_token"].as_str().unwrap().to_string();
        assert!(!access_token.is_empty());

        // 2. GET session metadata
        let resp = client
            .get(format!("{}/v1/live-sessions/{}", gateway_url, session_id))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let meta: Value = resp.json().await.unwrap();
        assert_eq!(meta["state"].as_str().unwrap(), "open");

        // 3. WebSocket connect with token
        let ws_url = format!(
            "ws://{}/v1/live-sessions/{}/stream?access_token={}",
            gateway_url.strip_prefix("http://").unwrap(),
            session_id,
            access_token
        );
        let (ws_stream, _) = connect_async(&ws_url).await.unwrap();
        let (mut write, mut read) = ws_stream.split();

        // 4. Send in-order chunks
        let payloads: Vec<Vec<u8>> = (0..10)
            .map(|i| {
                let data = vec![i as u8; 100];
                build_chunk_frame(i, 0, false, &data)
            })
            .collect();

        for frame in &payloads {
            write.send(Message::Binary(frame.clone())).await.unwrap();
        }

        // Verify acks
        let mut expected_watermark = 0;
        for _ in 0..10 {
            if let Some(Ok(Message::Text(text))) = read.next().await {
                let event: Value = serde_json::from_str(&text).unwrap();
                if event["type"] == "ack" {
                    let wm = event["watermark"].as_u64().unwrap() as u32;
                    assert!(wm >= expected_watermark);
                    expected_watermark = wm;
                }
            }
        }

        // 5. Send out-of-order chunks (new session for clean test)
        // ... (similar pattern with shuffled sequences, verify recording file)

        // 6. Send duplicate chunks
        // ... (seq 0,1,1,2 → verify recording has no duplicates)

        // 7. Send end_of_stream
        let eos_frame = build_chunk_frame(10, 0, true, &vec![10u8; 50]);
        write.send(Message::Binary(eos_frame)).await.unwrap();

        // 8. Close WebSocket
        write.send(Message::Close(None)).await.unwrap();

        // 9. Verify session is closed
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let resp = client
            .get(format!("{}/v1/live-sessions/{}", gateway_url, session_id))
            .send()
            .await
            .unwrap();
        let meta: Value = resp.json().await.unwrap();
        assert_eq!(meta["state"].as_str().unwrap(), "closed");
    }

    #[tokio::test]
    async fn test_invalid_token_rejected() {
        let (_docker, gateway_url) = setup().await;
        let ws_url = format!(
            "ws://{}/v1/live-sessions/{}/stream?access_token=invalid",
            gateway_url.strip_prefix("http://").unwrap(),
            uuid::Uuid::new_v4()
        );
        let result = connect_async(&ws_url).await;
        assert!(result.is_err()); // 401 response, upgrade refused
    }
}
```

**Test fixtures needed**:

- `build_chunk_frame(seq, flags, eos, payload)` helper that constructs a valid `sap-live-core` chunk frame
- `start_live_gateway(redis_port)` helper that spawns a live-gateway binary with test config
- A temp directory for the shared volume

**Category**: `deep` | **Skills**: [`programming`, `debugging`]

**Verify**: `cargo test --test live_gateway_sessions` — all scenario assertions pass

---

## Acceptance Criteria

- [ ] `POST /v1/live-sessions` creates session + returns access_token + refresh_token
- [ ] `POST /v1/live-sessions` with invalid rolling_correction config → 400 with descriptive error
- [ ] `GET /v1/live-sessions/{id}` returns session metadata (state, created_at, recording_size)
- [ ] `GET /v1/live-sessions/{id}` with nonexistent id → 404
- [ ] WebSocket upgrade authenticates via `access_token` query parameter
- [ ] Invalid/expired WebSocket tokens rejected (401 before upgrade)
- [ ] Chunks received as binary WebSocket messages parsed per `sap-live-core` frame format
- [ ] Chunks reordered by `sequence_index` before recording to shared volume file
- [ ] Duplicate `sequence_index` chunks handled idempotently (skipped, not duplicated in recording)
- [ ] Ack watermark events sent to client as `{ "type": "ack", "watermark": <N> }` after each contiguous flush
- [ ] `end_of_stream` flag closes recording file and finalizes
- [ ] Session state machine: last WebSocket disconnect triggers `open → closed` transition
- [ ] State machine uses Redis WATCH/MULTI for atomic transitions
- [ ] Recording file on shared volume at `/data/audio/live/{session_id}/recording.raw` contains correctly ordered concatenated audio
- [ ] Rolling correction config validated: `window_lifetime_seconds` ∈ [15,900], `turn_count` ∈ [5,50], mutually exclusive mode params
- [ ] `progressive_offline_quality` flag accepted and persisted; mutually exclusive with `rolling_correction.enabled == true` (addendum §3 → 400)
- [ ] Session seed data stored in Redis hash: `session:{id}` with fields `state`, `created_at`, `access_token_hash`, `config`

---

## Commit Strategy

Branch: `phase-12-live-gateway`

Atomic commits (in dependency order):

1. `feat(live-gateway): scaffold Cargo.toml, main.rs, session domain types`
2. `feat(live-gateway): add POST /v1/live-sessions with rolling_correction + progressive_offline_quality validation (mutually exclusive) and token minting`
3. `feat(live-gateway): add GET /v1/live-sessions/{id} metadata endpoint`
4. `feat(live-gateway): add WebSocket upgrade with query-param token authentication`
5. `feat(live-gateway): add chunk frame parsing and dual-tee recording with BTreeMap reorder`
6. `feat(live-gateway): add ack watermark emission over WebSocket`
7. `feat(live-gateway): add session state machine with Redis WATCH/MULTI atomic transitions`
8. `test(live-gateway): add unit tests for session creation, config validation, recorder, state machine`
9. `test(e2e): add live gateway session lifecycle integration test`
