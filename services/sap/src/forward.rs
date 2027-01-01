//! Any-gateway WebSocket forwarding over the cluster's encrypted forward protocol.

use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use axum::extract::ws::{CloseFrame, Message, WebSocket};
use sap_cluster::{
    ClusterError, ForwardConnection, ForwardFrame, ForwardHandler, ForwardIo, ForwardKind,
    ForwardReceiver, ForwardRefusal, ForwardRequestHeader, ForwardRuntime, ForwardSender, NodeId,
};
use sap_domain::{
    AppId, ConversationId, RecordingId, RecordingSource, ResourceOwner, SessionId, TenantId,
};
use serde_json::json;
use uuid::Uuid;

use crate::api::{ApiError, AppState};

/// Minimal WebSocket-like socket used by both live clients and forwarded owners.
#[async_trait]
pub(crate) trait LiveSocket: Send {
    async fn recv(&mut self) -> Option<Result<Message, ()>>;
    async fn send(&mut self, message: Message) -> Result<(), ()>;
}

#[async_trait]
impl LiveSocket for WebSocket {
    async fn recv(&mut self) -> Option<Result<Message, ()>> {
        WebSocket::recv(self)
            .await
            .map(|result| result.map_err(|_| ()))
    }

    async fn send(&mut self, message: Message) -> Result<(), ()> {
        WebSocket::send(self, message).await.map_err(|_| ())
    }
}

pub(crate) struct ChannelSocket {
    sender: ForwardSender,
    receiver: ForwardReceiver,
}

impl ChannelSocket {
    pub(crate) fn new(io: ForwardIo) -> Self {
        Self {
            sender: io.sender,
            receiver: io.receiver,
        }
    }
}

#[async_trait]
impl LiveSocket for ChannelSocket {
    async fn recv(&mut self) -> Option<Result<Message, ()>> {
        match self.receiver.recv().await? {
            Ok(frame) => Some(Ok(frame_to_message(frame))),
            Err(_) => Some(Err(())),
        }
    }

    async fn send(&mut self, message: Message) -> Result<(), ()> {
        self.sender
            .send(message_to_frame(message))
            .await
            .map_err(|_| ())
    }
}

fn message_to_frame(message: Message) -> ForwardFrame {
    match message {
        Message::Text(text) => ForwardFrame::Text(text.as_str().to_owned()),
        Message::Binary(bytes) => ForwardFrame::Binary(bytes),
        Message::Ping(bytes) => ForwardFrame::Ping(bytes),
        Message::Pong(bytes) => ForwardFrame::Pong(bytes),
        Message::Close(Some(frame)) => ForwardFrame::Close {
            code: Some(frame.code),
            reason: frame.reason.as_str().to_owned(),
        },
        Message::Close(None) => ForwardFrame::Close {
            code: None,
            reason: String::new(),
        },
    }
}

fn frame_to_message(frame: ForwardFrame) -> Message {
    match frame {
        ForwardFrame::Text(text) => Message::Text(text.into()),
        ForwardFrame::Binary(bytes) => Message::Binary(bytes),
        ForwardFrame::Ping(bytes) => Message::Ping(bytes),
        ForwardFrame::Pong(bytes) => Message::Pong(bytes),
        ForwardFrame::Close { code, reason } => match code {
            Some(code) => Message::Close(Some(CloseFrame {
                code,
                reason: reason.into(),
            })),
            None => Message::Close(None),
        },
    }
}

/// Shared late-bound application state for the cluster forward handler.
///
/// The cluster starts before `AppState` exists because `AppState` contains the cluster
/// handle. The server installs the completed state immediately after construction.
#[derive(Clone, Default)]
pub struct ForwardState {
    inner: Arc<RwLock<Option<AppState>>>,
}

impl ForwardState {
    /// Creates an empty forward state holder.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Installs the constructed server state.
    pub fn install(&self, state: AppState) {
        *self.inner.write().unwrap_or_else(PoisonError::into_inner) = Some(state);
    }

    /// Builds the cluster forwarding runtime wired to this holder.
    #[must_use]
    pub fn runtime(&self) -> ForwardRuntime {
        ForwardRuntime::new(Arc::new(SessionForwardHandler {
            state: self.inner.clone(),
        }))
    }
}

struct SessionForwardHandler {
    state: Arc<RwLock<Option<AppState>>>,
}

impl SessionForwardHandler {
    fn state(&self) -> Option<AppState> {
        self.state
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

fn parse_owner(header: &ForwardRequestHeader) -> Result<ResourceOwner, ForwardRefusal> {
    let tenant_id =
        Uuid::parse_str(&header.tenant_id).map_err(|_| ForwardRefusal::InvalidRequest {
            reason: "invalid tenant id".into(),
        })?;
    let app_id = Uuid::parse_str(&header.app_id).map_err(|_| ForwardRefusal::InvalidRequest {
        reason: "invalid app id".into(),
    })?;
    Ok(ResourceOwner {
        tenant_id: TenantId(tenant_id),
        app_id: AppId(app_id),
    })
}

fn parse_resource_id(header: &ForwardRequestHeader) -> Result<Uuid, ForwardRefusal> {
    Uuid::parse_str(&header.resource_id).map_err(|_| ForwardRefusal::InvalidRequest {
        reason: "invalid resource id".into(),
    })
}

#[async_trait]
impl ForwardHandler for SessionForwardHandler {
    async fn accept(
        &self,
        _requester: &NodeId,
        header: &ForwardRequestHeader,
    ) -> Result<(), ForwardRefusal> {
        let state = self.state().ok_or_else(|| ForwardRefusal::Unavailable {
            reason: "server forwarding handler is not installed".into(),
        })?;
        if state.cluster.is_none() {
            return Err(ForwardRefusal::Unavailable {
                reason: "clustering is not enabled on this node".into(),
            });
        }
        let owner = parse_owner(header)?;
        let resource_id = parse_resource_id(header)?;
        let unavailable = |error: crate::api::ApiError| ForwardRefusal::Unavailable {
            reason: error.to_string(),
        };
        match header.kind {
            ForwardKind::SessionStream => {
                let session_id = SessionId(resource_id);
                let session = state
                    .store
                    .get_session(owner, session_id)
                    .await
                    .ok()
                    .flatten()
                    .ok_or_else(|| ForwardRefusal::Unavailable {
                        reason: "session not found".into(),
                    })?;
                crate::session::require_local_cluster_owner(&state, session.id)
                    .await
                    .map_err(unavailable)?;
                if !state.audio_stores.contains(&session.destination) {
                    return Err(ForwardRefusal::Unavailable {
                        reason: "session destination is not configured on this node".into(),
                    });
                }
            }
            ForwardKind::RecordingStream => {
                let record = state
                    .store
                    .get_recording(owner, RecordingId(resource_id))
                    .await
                    .ok()
                    .flatten()
                    .ok_or_else(|| ForwardRefusal::Unavailable {
                        reason: "recording not found".into(),
                    })?;
                let session = state
                    .store
                    .get_session(owner, record.session_id)
                    .await
                    .ok()
                    .flatten()
                    .ok_or_else(|| ForwardRefusal::Unavailable {
                        reason: "session not found".into(),
                    })?;
                if record.source == RecordingSource::Live {
                    crate::session::require_local_cluster_owner(&state, session.id)
                        .await
                        .map_err(unavailable)?;
                }
                if !state.audio_stores.contains(&session.destination) {
                    return Err(ForwardRefusal::Unavailable {
                        reason: "recording destination is not configured on this node".into(),
                    });
                }
            }
            ForwardKind::ConversationStream => {
                let conversation = state
                    .store
                    .get_conversation(owner, ConversationId(resource_id))
                    .await
                    .ok()
                    .flatten()
                    .ok_or_else(|| ForwardRefusal::Unavailable {
                        reason: "conversation not found".into(),
                    })?;
                let session = state
                    .store
                    .get_session(owner, conversation.session_id)
                    .await
                    .ok()
                    .flatten()
                    .ok_or_else(|| ForwardRefusal::Unavailable {
                        reason: "session not found".into(),
                    })?;
                crate::session::require_local_cluster_owner(&state, session.id)
                    .await
                    .map_err(unavailable)?;
                if !state.audio_stores.contains(&session.destination) {
                    return Err(ForwardRefusal::Unavailable {
                        reason: "conversation destination is not configured on this node".into(),
                    });
                }
            }
        }
        Ok(())
    }

    async fn run(
        &self,
        _requester: NodeId,
        header: ForwardRequestHeader,
        io: ForwardIo,
    ) -> Result<(), ClusterError> {
        let Some(state) = self.state() else {
            return Ok(());
        };
        let Ok(owner) = parse_owner(&header) else {
            return Ok(());
        };
        let Ok(resource_id) = parse_resource_id(&header) else {
            return Ok(());
        };
        let expires_at = header.expires_at_ms.map(|ms| {
            let remaining = ms.saturating_sub(sap_cluster::unix_ms());
            tokio::time::Instant::now() + Duration::from_millis(remaining)
        });
        let mut socket = ChannelSocket::new(io);
        match header.kind {
            ForwardKind::SessionStream => {
                let session_id = SessionId(resource_id);
                if let Err(error) =
                    crate::session::require_local_cluster_owner(&state, session_id).await
                {
                    let _ = crate::session::send(
                        &mut socket,
                        json!({"type": "error", "code": "unavailable", "message": error.to_string(), "fatal": true}),
                    )
                    .await;
                    return Ok(());
                }
                let Some(session) = state
                    .store
                    .get_session(owner, session_id)
                    .await
                    .ok()
                    .flatten()
                else {
                    let _ = crate::session::send(
                        &mut socket,
                        json!({"type": "error", "code": "not_found", "message": "session not found", "fatal": true}),
                    )
                    .await;
                    return Ok(());
                };
                let Ok(recording_id) = state
                    .store
                    .ensure_recording(owner, session_id, RecordingSource::Live)
                    .await
                else {
                    return Ok(());
                };
                let Some(record) = state
                    .store
                    .get_recording(owner, recording_id)
                    .await
                    .ok()
                    .flatten()
                else {
                    return Ok(());
                };
                let requirements = state
                    .compliance
                    .requirements_for_policy(&session.policy)
                    .await;
                if let Err(error) = crate::compliance::validate_backends(
                    &state,
                    Some(owner.tenant_id),
                    &requirements,
                )
                .await
                {
                    let _ = crate::session::send(
                        &mut socket,
                        json!({"type": "error", "code": "compliance_denied", "message": error.to_string(), "fatal": true}),
                    )
                    .await;
                    return Ok(());
                }
                let live_permit = match crate::recording_stream::admit_server_live(
                    &state,
                    record.source,
                    session.draft_mode,
                ) {
                    Ok(permit) => permit,
                    Err(error) => {
                        let _ = crate::session::send(
                            &mut socket,
                            json!({"type": "error", "code": "unavailable", "message": error.to_string(), "fatal": true}),
                        )
                        .await;
                        return Ok(());
                    }
                };
                crate::recording_stream::serve_stream(
                    &mut socket,
                    state,
                    owner,
                    header.user_ref,
                    record,
                    header.after,
                    expires_at,
                    live_permit,
                )
                .await;
            }
            ForwardKind::RecordingStream => {
                let Some(record) = state
                    .store
                    .get_recording(owner, RecordingId(resource_id))
                    .await
                    .ok()
                    .flatten()
                else {
                    let _ = crate::session::send(
                        &mut socket,
                        json!({"type": "error", "code": "not_found", "message": "recording not found", "fatal": true}),
                    )
                    .await;
                    return Ok(());
                };
                let Some(session) = state
                    .store
                    .get_session(owner, record.session_id)
                    .await
                    .ok()
                    .flatten()
                else {
                    return Ok(());
                };
                if record.source == RecordingSource::Live
                    && let Err(error) =
                        crate::session::require_local_cluster_owner(&state, session.id).await
                {
                    let _ = crate::session::send(
                        &mut socket,
                        json!({"type": "error", "code": "unavailable", "message": error.to_string(), "fatal": true}),
                    )
                    .await;
                    return Ok(());
                }
                let requirements = state
                    .compliance
                    .requirements_for_policy(&session.policy)
                    .await;
                if let Err(error) = crate::compliance::validate_backends(
                    &state,
                    Some(owner.tenant_id),
                    &requirements,
                )
                .await
                {
                    let _ = crate::session::send(
                        &mut socket,
                        json!({"type": "error", "code": "compliance_denied", "message": error.to_string(), "fatal": true}),
                    )
                    .await;
                    return Ok(());
                }
                let live_permit = match crate::recording_stream::admit_server_live(
                    &state,
                    record.source,
                    session.draft_mode,
                ) {
                    Ok(permit) => permit,
                    Err(error) => {
                        let _ = crate::session::send(
                            &mut socket,
                            json!({"type": "error", "code": "unavailable", "message": error.to_string(), "fatal": true}),
                        )
                        .await;
                        return Ok(());
                    }
                };
                crate::recording_stream::serve_stream(
                    &mut socket,
                    state,
                    owner,
                    header.user_ref,
                    record,
                    header.after,
                    expires_at,
                    live_permit,
                )
                .await;
            }
            ForwardKind::ConversationStream => {
                let Some(conversation) = state
                    .store
                    .get_conversation(owner, ConversationId(resource_id))
                    .await
                    .ok()
                    .flatten()
                else {
                    let _ = crate::session::send(
                        &mut socket,
                        json!({"type": "error", "code": "not_found", "message": "conversation not found", "fatal": true}),
                    )
                    .await;
                    return Ok(());
                };
                let Some(session) = state
                    .store
                    .get_session(owner, conversation.session_id)
                    .await
                    .ok()
                    .flatten()
                else {
                    return Ok(());
                };
                if let Err(error) =
                    crate::session::require_local_cluster_owner(&state, session.id).await
                {
                    let _ = crate::session::send(
                        &mut socket,
                        json!({"type": "error", "code": "unavailable", "message": error.to_string(), "fatal": true}),
                    )
                    .await;
                    return Ok(());
                }
                let requirements = state
                    .compliance
                    .requirements_for_policy(&session.policy)
                    .await;
                if let Err(error) = crate::compliance::validate_backends(
                    &state,
                    Some(owner.tenant_id),
                    &requirements,
                )
                .await
                {
                    let _ = crate::session::send(
                        &mut socket,
                        json!({"type": "error", "code": "compliance_denied", "message": error.to_string(), "fatal": true}),
                    )
                    .await;
                    return Ok(());
                }
                crate::conversations::handle_conversation_socket(
                    &mut socket,
                    state,
                    owner,
                    conversation,
                    expires_at,
                    header.user_ref,
                )
                .await;
            }
        }
        Ok(())
    }
}

pub(crate) struct ForwardStreamOptions {
    pub kind: ForwardKind,
    pub owner: ResourceOwner,
    pub resource_id: Uuid,
    pub after: i64,
    pub expires_at: Option<tokio::time::Instant>,
    pub user_ref: Option<String>,
}

/// Opens an encrypted forward connection from this gateway to `owner_node`.
pub(crate) async fn open_forward_stream(
    state: &AppState,
    owner_node: &NodeId,
    options: ForwardStreamOptions,
) -> Result<ForwardConnection, ApiError> {
    let ForwardStreamOptions {
        kind,
        owner,
        resource_id,
        after,
        expires_at,
        user_ref,
    } = options;
    let cluster = state
        .cluster
        .as_ref()
        .ok_or_else(|| ApiError::Unavailable("clustering is not enabled".into()))?;
    let expires_at_ms = expires_at.map(|deadline| {
        let remaining = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .as_millis();
        sap_cluster::unix_ms().saturating_add(u64::try_from(remaining).unwrap_or(u64::MAX))
    });
    let header = ForwardRequestHeader {
        request_id: format!("{kind:?}:{resource_id}:{}", Uuid::new_v4()),
        kind,
        tenant_id: owner.tenant_id.to_string(),
        app_id: owner.app_id.to_string(),
        resource_id: resource_id.to_string(),
        after,
        expires_at_ms,
        user_ref,
    };
    cluster
        .forward_to(owner_node, header)
        .await
        .map_err(|error| ApiError::Unavailable(error.to_string()))
}

/// Bridges a client WebSocket to an accepted owner forward connection.
///
/// After the client closes or disconnects, remaining queued frames are flushed to
/// the owner and the bridge waits up to [`CLOSE_FLUSH_GRACE`] for the owner to finish
/// before dropping the connection guard and closing the encrypted link.
pub(crate) async fn bridge_websocket(mut socket: WebSocket, mut connection: ForwardConnection) {
    const CLOSE_FLUSH_GRACE: Duration = Duration::from_secs(5);
    let sender = connection.sender();
    let mut client_closed = false;
    let mut close_sent = false;
    let mut close_deadline: Option<tokio::time::Instant> = None;
    loop {
        tokio::select! {
            message = socket.recv(), if !client_closed => match message {
                Some(Ok(message)) => {
                    let closing = matches!(message, Message::Close(_));
                    if sender.send(message_to_frame(message)).await.is_err() {
                        break;
                    }
                    if closing {
                        close_sent = true;
                        client_closed = true;
                        close_deadline =
                            Some(tokio::time::Instant::now() + CLOSE_FLUSH_GRACE);
                    }
                }
                Some(Err(_)) | None => {
                    if !close_sent {
                        let _ = sender
                            .send(ForwardFrame::Close {
                                code: None,
                                reason: String::new(),
                            })
                            .await;
                        close_sent = true;
                    }
                    client_closed = true;
                    close_deadline = Some(tokio::time::Instant::now() + CLOSE_FLUSH_GRACE);
                }
            },
            frame = connection.recv() => match frame {
                Some(Ok(frame)) => {
                    let closing = matches!(frame, ForwardFrame::Close { .. });
                    if socket.send(frame_to_message(frame)).await.is_err()
                        && !client_closed
                    {
                        if !close_sent {
                            let _ = sender
                                .send(ForwardFrame::Close {
                                    code: None,
                                    reason: String::new(),
                                })
                                .await;
                            close_sent = true;
                        }
                        client_closed = true;
                        close_deadline =
                            Some(tokio::time::Instant::now() + CLOSE_FLUSH_GRACE);
                        continue;
                    }
                    if closing {
                        break;
                    }
                }
                Some(Err(_)) | None => {
                    if !client_closed {
                        let _ = socket.send(Message::Close(None)).await;
                    }
                    break;
                }
            },
            () = async {
                match close_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            }, if client_closed => {
                break;
            },
        }
    }
}
