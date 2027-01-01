//! Browser recording capability, socket authentication, and reconnect handling.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use axum::extract::ws::{CloseFrame, Message};
use axum::http::HeaderMap;
use sap_domain::{PrincipalId, ResourceKind, ResourceOwner, SessionId};
use sap_store::Store;
use serde_json::{Value, json};
use tokio::sync::watch;
use uuid::Uuid;

use crate::api::{ApiError, AppState};
use crate::auth::{
    Action, AuthError, Caller, caller_from_reconnect_record, generate_api_key, hash_credential,
};
use crate::forward::LiveSocket;

/// Offline lifetime of a recording reconnect token.
pub(crate) const RECONNECT_TTL_SECONDS: i64 = 15 * 60;
/// Deadline for the first WebSocket authentication frame.
pub(crate) const WS_AUTH_DEADLINE: Duration = Duration::from_secs(3);
/// Maximum size of the first WebSocket authentication frame.
pub(crate) const WS_AUTH_FRAME_LIMIT: usize = 2048;
/// Maximum pending unauthenticated WebSocket connections per source.
pub(crate) const WS_PENDING_LIMIT: usize = 128;
/// Maximum WebSocket handshakes per source per minute.
pub(crate) const WS_HANDSHAKE_LIMIT: i64 = 300;
/// How often a connected socket refreshes its reconnect token offline window.
const RECONNECT_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
/// Minimum interval between activity-driven reconnect token refreshes.
const RECONNECT_ACTIVITY_REFRESH: Duration = Duration::from_secs(1);

/// Why sap is closing a live WebSocket connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CloseReason {
    /// A consumed reconnect token was presented again.
    ReconnectReused,
    /// App/key/grant credential was revoked.
    CredentialRevoked,
    /// Owning tenant is no longer active.
    TenantInactive,
    /// Recording or conversation session closed.
    SessionClosed,
    /// Recording or conversation was deleted.
    RecordingDeleted,
}

impl CloseReason {
    const fn code(self) -> &'static str {
        match self {
            Self::ReconnectReused => "reconnect_reused",
            Self::CredentialRevoked => "credential_revoked",
            Self::TenantInactive => "tenant_inactive",
            Self::SessionClosed => "session_closed",
            Self::RecordingDeleted => "recording_deleted",
        }
    }

    const fn message(self) -> &'static str {
        match self {
            Self::ReconnectReused => "reconnect token was reused",
            Self::CredentialRevoked => "credential is no longer valid",
            Self::TenantInactive => "tenant is not active",
            Self::SessionClosed => "session is closed",
            Self::RecordingDeleted => "resource was deleted",
        }
    }
}

struct ConnectionEntry {
    sender: watch::Sender<Option<CloseReason>>,
    tenant_id: sap_domain::TenantId,
    app_id: sap_domain::AppId,
    principal_id: Option<PrincipalId>,
    resource_kind: ResourceKind,
    resource_id: Uuid,
    session_id: Option<Uuid>,
}

#[derive(Default)]
struct Registry {
    connections: HashMap<Uuid, ConnectionEntry>,
    pending: HashMap<String, usize>,
}

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(Registry::default()))
}

fn lock_registry() -> std::sync::MutexGuard<'static, Registry> {
    registry().lock().unwrap_or_else(PoisonError::into_inner)
}

/// Guard keeping a live connection registered until it drops.
pub(crate) struct ConnectionGuard {
    id: Uuid,
    receiver: watch::Receiver<Option<CloseReason>>,
}

impl ConnectionGuard {
    /// Returns a cloneable receiver notified when the connection should close.
    pub(crate) fn receiver(&self) -> watch::Receiver<Option<CloseReason>> {
        self.receiver.clone()
    }
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        lock_registry().connections.remove(&self.id);
    }
}

/// Registers a live connection under its owner and bound resource.
pub(crate) fn register_connection(
    owner: ResourceOwner,
    principal_id: Option<PrincipalId>,
    resource_kind: ResourceKind,
    resource_id: Uuid,
    session_id: Option<Uuid>,
) -> ConnectionGuard {
    let id = Uuid::now_v7();
    let (sender, receiver) = watch::channel(None);
    lock_registry().connections.insert(
        id,
        ConnectionEntry {
            sender,
            tenant_id: owner.tenant_id,
            app_id: owner.app_id,
            principal_id,
            resource_kind,
            resource_id,
            session_id,
        },
    );
    ConnectionGuard { id, receiver }
}

fn close_matching(reason: CloseReason, predicate: impl Fn(&ConnectionEntry) -> bool) {
    let registry = lock_registry();
    for entry in registry.connections.values() {
        if predicate(entry) {
            entry.sender.send_replace(Some(reason));
        }
    }
}

/// Closes every connection bound to a session.
pub(crate) fn close_session(session_id: SessionId, reason: CloseReason) {
    close_matching(reason, |entry| entry.session_id == Some(session_id.0));
}

/// Closes every connection bound to one resource.
pub(crate) fn close_resource(kind: ResourceKind, resource_id: Uuid, reason: CloseReason) {
    close_matching(reason, |entry| {
        entry.resource_kind == kind && entry.resource_id == resource_id
    });
}

/// Closes every connection owned by a tenant.
pub(crate) fn close_tenant(tenant_id: sap_domain::TenantId, reason: CloseReason) {
    close_matching(reason, |entry| entry.tenant_id == tenant_id);
}

/// Closes every connection owned by an app.
pub(crate) fn close_app(app_id: sap_domain::AppId, reason: CloseReason) {
    close_matching(reason, |entry| entry.app_id == app_id);
}

/// Closes every connection authenticated by a principal.
pub(crate) fn close_principal(principal_id: PrincipalId, reason: CloseReason) {
    close_matching(reason, |entry| entry.principal_id == Some(principal_id));
}

/// Guard accounting for one pending unauthenticated WebSocket handshake.
pub(crate) struct PendingGuard {
    key: String,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        let mut registry = lock_registry();
        if let Some(count) = registry.pending.get_mut(&self.key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                registry.pending.remove(&self.key);
            }
        }
    }
}

/// Enters the pending-connection set for a source, enforcing the cap.
pub(crate) fn enter_pending(source: &str) -> Result<PendingGuard, ApiError> {
    let mut registry = lock_registry();
    let count = registry.pending.entry(source.to_owned()).or_insert(0);
    if *count >= WS_PENDING_LIMIT {
        return Err(ApiError::RateLimited);
    }
    *count += 1;
    Ok(PendingGuard {
        key: source.to_owned(),
    })
}

/// Applies the unauthenticated handshake rate limit for a source.
pub(crate) async fn check_ws_handshake(state: &AppState, source: &str) -> Result<(), ApiError> {
    let source_key = format!("source:{source}");
    if state
        .store
        .auth_failure_limited(&source_key, 20)
        .await
        .unwrap_or(false)
    {
        return Err(ApiError::RateLimited);
    }
    if !state
        .store
        .consume_ws_handshake(&source_key, WS_HANDSHAKE_LIMIT)
        .await?
    {
        return Err(ApiError::RateLimited);
    }
    Ok(())
}

/// Counts an authenticated WebSocket handshake against tenant request limits.
pub(crate) async fn check_authenticated_handshake(
    state: &AppState,
    caller: &Caller,
) -> Result<(), ApiError> {
    let Ok(owner) = caller.owner() else {
        return Ok(());
    };
    let user_ref = caller.user_ref().map(str::to_owned);
    match state
        .store
        .check_rate_limit(
            owner,
            user_ref.as_deref(),
            crate::quotas::REQUESTS_PER_MINUTE,
        )
        .await?
    {
        sap_store::RateLimitDecision::Allowed => Ok(()),
        sap_store::RateLimitDecision::Limited => Err(ApiError::RateLimited),
    }
}

/// Returns a query credential parameter or a credential-prefixed value, if present.
pub(crate) fn query_credential(query: Option<&str>) -> Option<(String, String)> {
    let query = query?;
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        let key = key.to_ascii_lowercase();
        if matches!(
            key.as_str(),
            "ticket" | "access_token" | "token" | "credential" | "authorization"
        ) || has_credential_prefix(value)
        {
            return Some((key, value.to_owned()));
        }
    }
    None
}

fn has_credential_prefix(value: &str) -> bool {
    let value = value.trim_matches('"');
    ["sapk_", "sapg_", "sapt_", "sapr_"]
        .iter()
        .any(|prefix| value.starts_with(prefix))
}

/// Returns true when a browser tried to pass a credential in a cookie or subprotocol.
pub(crate) fn headers_leak_credentials(headers: &HeaderMap) -> bool {
    if let Some(cookie) = headers
        .get(axum::http::header::COOKIE)
        .and_then(|v| v.to_str().ok())
    {
        for pair in cookie.split(';') {
            let pair = pair.trim();
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim();
            if matches!(
                key.as_str(),
                "ticket" | "access_token" | "token" | "credential" | "authorization"
            ) || has_credential_prefix(value)
            {
                return true;
            }
        }
    }
    if let Some(protocols) = headers
        .get(axum::http::header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|v| v.to_str().ok())
    {
        for protocol in protocols.split(',') {
            let protocol = protocol.trim();
            if has_credential_prefix(protocol)
                || protocol.contains("sapt_")
                || protocol.contains("sapr_")
            {
                return true;
            }
        }
    }
    false
}

/// Sends a fatal error message and closes the socket cleanly.
pub(crate) async fn send_error_close<S: LiveSocket>(socket: &mut S, code: &str, message: &str) {
    let _ = crate::session::send(
        socket,
        json!({"type": "error", "code": code, "message": message, "fatal": true}),
    )
    .await;
    let _ = socket
        .send(Message::Close(Some(CloseFrame {
            code: close_code(code),
            reason: code.to_owned().into(),
        })))
        .await;
}

fn close_code(code: &str) -> u16 {
    match code {
        "rate_limited" => 4429,
        "forbidden" | "tenant_inactive" | "credential_revoked" => 4403,
        _ => 4401,
    }
}

fn close_reason_for_api(error: &ApiError) -> (&'static str, String) {
    match error {
        ApiError::Unauthorized => ("unauthorized", "unauthorized".into()),
        ApiError::Forbidden => ("forbidden", "forbidden".into()),
        ApiError::NotFound(_) => ("not_found", "resource not found".into()),
        ApiError::RateLimited => ("rate_limited", "rate limited".into()),
        ApiError::Conflict(message) => ("conflict", message.clone()),
        ApiError::BadRequest(message) => ("bad_request", message.clone()),
        other => ("error", other.to_string()),
    }
}

/// Sends an API error over an upgraded socket and closes it.
pub(crate) async fn send_api_error_close<S: LiveSocket>(socket: &mut S, error: &ApiError) {
    let (code, message) = close_reason_for_api(error);
    send_error_close(socket, code, &message).await;
}

struct ReconnectState {
    token_hash: Vec<u8>,
    ttl_seconds: i64,
}

/// Socket wrapper that closes on session/credential revocation and refreshes reconnect tokens.
pub(crate) struct GuardedSocket<S> {
    inner: S,
    guard: ConnectionGuard,
    reconnect: Option<ReconnectState>,
    store: Option<Store>,
    last_refresh: Option<Instant>,
}

impl<S> GuardedSocket<S> {
    /// Wraps a socket with connection closure and reconnect refresh behavior.
    pub(crate) fn new(
        inner: S,
        guard: ConnectionGuard,
        store: Store,
        reconnect_token_hash: Option<Vec<u8>>,
    ) -> Self {
        let reconnect = reconnect_token_hash.map(|token_hash| ReconnectState {
            token_hash,
            ttl_seconds: RECONNECT_TTL_SECONDS,
        });
        let last_refresh = reconnect.as_ref().map(|_| Instant::now());
        Self {
            inner,
            guard,
            reconnect,
            store: Some(store),
            last_refresh,
        }
    }

    async fn refresh(&mut self, minimum_elapsed: Duration) -> bool {
        let Some(reconnect) = self.reconnect.as_ref() else {
            return true;
        };
        if self
            .last_refresh
            .is_some_and(|instant| instant.elapsed() < minimum_elapsed)
        {
            return true;
        }
        let Some(store) = self.store.as_ref() else {
            return true;
        };
        match store
            .refresh_reconnect_token(&reconnect.token_hash, reconnect.ttl_seconds)
            .await
        {
            Ok(active) => {
                if active {
                    self.last_refresh = Some(Instant::now());
                }
                active
            }
            Err(error) => {
                tracing::warn!(%error, "failed to refresh reconnect token; keeping socket open");
                self.last_refresh = Some(Instant::now());
                true
            }
        }
    }
}

#[async_trait::async_trait]
impl<S: LiveSocket + Send> LiveSocket for GuardedSocket<S> {
    async fn recv(&mut self) -> Option<Result<Message, ()>> {
        loop {
            let guard_receiver = self.guard.receiver();
            let reason = *guard_receiver.borrow();
            if let Some(reason) = reason {
                send_error_close(&mut self.inner, reason.code(), reason.message()).await;
                return None;
            }
            if !self.refresh(RECONNECT_ACTIVITY_REFRESH).await {
                self.reconnect = None;
                send_error_close(
                    &mut self.inner,
                    CloseReason::CredentialRevoked.code(),
                    CloseReason::CredentialRevoked.message(),
                )
                .await;
                return None;
            }
            let deadline = self.last_refresh.map(|instant| {
                tokio::time::Instant::from_std(instant + RECONNECT_REFRESH_INTERVAL)
            });
            let mut close_rx = self.guard.receiver();
            tokio::select! {
                changed = close_rx.changed() => {
                    if changed.is_err() {
                        return None;
                    }
                    continue;
                }
                () = async {
                    match deadline {
                        Some(deadline) => tokio::time::sleep_until(deadline).await,
                        None => std::future::pending::<()>().await,
                    }
                }, if self.reconnect.is_some() => {
                    let _ = self.refresh(RECONNECT_REFRESH_INTERVAL).await;
                    continue;
                }
                message = self.inner.recv() => {
                    if matches!(message, Some(Ok(_))) {
                        let _ = self.refresh(RECONNECT_ACTIVITY_REFRESH).await;
                    }
                    return message;
                }
            }
        }
    }

    async fn send(&mut self, message: Message) -> Result<(), ()> {
        self.inner.send(message).await
    }
}

/// Authentication frame parsed from the first WebSocket JSON message.
pub(crate) struct AuthFrame {
    /// Raw ticket or reconnect token.
    pub credential: String,
    /// Optional event cursor supplied with authentication.
    pub after: Option<i64>,
}

/// Failure while reading the first WebSocket authentication frame.
pub(crate) enum AuthFrameError {
    /// No frame arrived before the deadline.
    Timeout,
    /// Connection closed before authentication.
    Closed,
    /// Frame was not an authentication JSON object.
    Invalid(&'static str),
}

/// Reads and validates the first WebSocket authentication frame.
pub(crate) async fn read_auth_frame<S: LiveSocket>(
    socket: &mut S,
    deadline: tokio::time::Instant,
) -> Result<AuthFrame, AuthFrameError> {
    let message = match tokio::time::timeout_at(deadline, socket.recv()).await {
        Err(_) => return Err(AuthFrameError::Timeout),
        Ok(None) | Ok(Some(Err(()))) => return Err(AuthFrameError::Closed),
        Ok(Some(Ok(message))) => message,
    };
    let Message::Text(text) = message else {
        return Err(AuthFrameError::Invalid("auth_required"));
    };
    if text.len() > WS_AUTH_FRAME_LIMIT {
        return Err(AuthFrameError::Invalid("auth_frame_too_large"));
    }
    let value: Value =
        serde_json::from_str(&text).map_err(|_| AuthFrameError::Invalid("invalid_auth_frame"))?;
    let object = value
        .as_object()
        .ok_or(AuthFrameError::Invalid("invalid_auth_frame"))?;
    if let Some(kind) = object.get("type").and_then(Value::as_str)
        && !matches!(kind, "auth" | "authenticate" | "reconnect")
    {
        return Err(AuthFrameError::Invalid("invalid_auth_frame"));
    }
    let credential = ["ticket", "reconnect_token", "token", "credential"]
        .iter()
        .find_map(|key| object.get(*key).and_then(Value::as_str))
        .filter(|value| !value.is_empty() && value.len() <= 1024)
        .ok_or(AuthFrameError::Invalid("invalid_auth_frame"))?;
    let after = object
        .get("after")
        .and_then(Value::as_i64)
        .filter(|value| *value >= 0);
    Ok(AuthFrame {
        credential: credential.to_owned(),
        after,
    })
}

/// Kind of successful socket authentication.
pub(crate) enum SocketCredential {
    /// Fresh short-lived capability ticket.
    Ticket,
    /// Rotated reconnect token bound to this session.
    Reconnect {
        /// Session the token belongs to.
        session_id: SessionId,
    },
}

async fn record_auth_failure(state: &AppState, source_key: &str, credential: Option<&str>) {
    let _ = state.store.record_auth_failure(source_key).await;
    if let Some(credential) = credential {
        let key = format!("{source_key}:{:?}", hash_credential(credential));
        let _ = state.store.record_auth_failure(&key).await;
    }
}

/// Authenticates a pending WebSocket's first message.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn authenticate_socket<S: LiveSocket>(
    state: &AppState,
    socket: &mut S,
    resource_kind: ResourceKind,
    resource_id: Uuid,
    operation: &str,
    origin: Option<&str>,
    source_key: &str,
) -> Result<(Caller, SocketCredential, Option<i64>), ()> {
    let deadline = tokio::time::Instant::now() + WS_AUTH_DEADLINE;
    let frame = match read_auth_frame(socket, deadline).await {
        Ok(frame) => frame,
        Err(AuthFrameError::Closed) => return Err(()),
        Err(AuthFrameError::Timeout) => {
            record_auth_failure(state, source_key, None).await;
            send_error_close(socket, "auth_timeout", "authentication timed out").await;
            return Err(());
        }
        Err(AuthFrameError::Invalid(code)) => {
            record_auth_failure(state, source_key, None).await;
            send_error_close(socket, code, "authentication failed").await;
            return Err(());
        }
    };
    let after = frame.after;
    let credential = frame.credential;
    if credential.starts_with("sapt_") {
        match state
            .auth
            .authenticate_ticket(&credential, resource_kind, resource_id, operation, origin)
            .await
        {
            Ok(caller) => return Ok((caller, SocketCredential::Ticket, after)),
            Err(AuthError::TenantInactive) => {
                record_auth_failure(state, source_key, Some(&credential)).await;
                send_error_close(socket, "tenant_inactive", "tenant is not active").await;
                return Err(());
            }
            Err(_) => {
                record_auth_failure(state, source_key, Some(&credential)).await;
                send_error_close(socket, "auth_failed", "invalid or expired ticket").await;
                return Err(());
            }
        }
    }
    if credential.starts_with("sapr_") {
        match state
            .store
            .consume_reconnect_token(
                &hash_credential(&credential),
                resource_kind,
                resource_id,
                operation,
            )
            .await
        {
            Ok(sap_store::ReconnectOutcome::Valid(record)) => {
                let session_id = SessionId(record.session_id);
                return match caller_from_reconnect_record(*record) {
                    Ok(caller) => Ok((caller, SocketCredential::Reconnect { session_id }, after)),
                    Err(_) => {
                        record_auth_failure(state, source_key, Some(&credential)).await;
                        send_error_close(socket, "auth_failed", "reconnect token is invalid").await;
                        Err(())
                    }
                };
            }
            Ok(sap_store::ReconnectOutcome::Reuse { session_id }) => {
                close_session(SessionId(session_id), CloseReason::ReconnectReused);
                record_auth_failure(state, source_key, Some(&credential)).await;
                send_error_close(socket, "reconnect_reused", "reconnect token was reused").await;
                return Err(());
            }
            Ok(sap_store::ReconnectOutcome::Expired) => {
                record_auth_failure(state, source_key, Some(&credential)).await;
                send_error_close(socket, "reconnect_expired", "reconnect token expired").await;
                return Err(());
            }
            Ok(sap_store::ReconnectOutcome::Invalid) | Err(_) => {
                record_auth_failure(state, source_key, Some(&credential)).await;
                send_error_close(socket, "auth_failed", "reconnect token is invalid").await;
                return Err(());
            }
        }
    }
    record_auth_failure(state, source_key, Some(&credential)).await;
    send_error_close(socket, "auth_failed", "invalid credential").await;
    Err(())
}

/// Issues a fresh hashed reconnect token for a connection's exact operation.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn issue_reconnect(
    state: &AppState,
    caller: &Caller,
    resource_kind: ResourceKind,
    resource_id: Uuid,
    session_id: SessionId,
    operation: &str,
) -> Result<(String, Vec<u8>), ApiError> {
    let owner = caller.owner()?;
    let token = generate_api_key("sapr_");
    let token_hash = hash_credential(&token);
    let scopes: Vec<String> = caller.scopes.iter().cloned().collect();
    let created = state
        .store
        .issue_reconnect_token(
            Uuid::now_v7(),
            &token_hash,
            owner,
            caller.principal_id,
            caller.grant().map(|grant| grant.id),
            resource_kind,
            resource_id,
            session_id.0,
            operation,
            caller.user_ref(),
            caller.role.as_str(),
            &scopes,
            RECONNECT_TTL_SECONDS,
        )
        .await?;
    if !created {
        return Err(ApiError::Forbidden);
    }
    Ok((token, token_hash))
}

/// Returns the resource operation for an HTTP recording route.
pub(crate) fn capability_target(
    path: &str,
    method: &str,
) -> Option<(ResourceKind, Uuid, &'static str)> {
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    match segments.as_slice() {
        ["v1", "recordings", id, "chunks"] if method == "POST" => {
            Some((ResourceKind::Recording, id.parse().ok()?, "upload"))
        }
        ["v1", "recordings", id, "finalize"] if method == "POST" => {
            Some((ResourceKind::Recording, id.parse().ok()?, "upload"))
        }
        ["v1", "recordings", id, "audio"] if method == "GET" => {
            Some((ResourceKind::Recording, id.parse().ok()?, "download"))
        }
        _ => None,
    }
}

/// Returns the action a recording ticket operation must hold.
pub(crate) fn recording_operation_action(
    source: sap_domain::RecordingSource,
    operation: &str,
) -> Action {
    match operation {
        "stream" => match source {
            sap_domain::RecordingSource::Live => Action::LiveUse,
            sap_domain::RecordingSource::Upload => Action::AudioWrite,
        },
        "upload" => Action::AudioWrite,
        "events" | "download" => Action::JobsRead,
        _ => Action::JobsRead,
    }
}

/// Returns true when the path is a recording/conversation WebSocket route.
pub(crate) fn is_ws_auth_path(path: &str) -> bool {
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    matches!(
        segments.as_slice(),
        ["v1", "recordings", _, "stream"]
            | ["v1", "recordings", _, "events", "stream"]
            | ["v1", "conversations", _, "stream"]
    )
}
