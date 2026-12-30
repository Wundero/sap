//! Encrypted, bounded gateway forwarding for client session streams.
//!
//! A gateway that receives a WebSocket for a session owned by another node opens a
//! dedicated iroh connection to that owner. Admission is checked with the same
//! allowlist / shared-secret proof model as remote execution, bound to the requester
//! id and canonical request header. Messages are relayed as bounded frames over the
//! encrypted connection; gossip never carries stream data.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

use crate::error::ClusterError;
use crate::id::NodeId;
use crate::state::{AdmissionPolicy, hex_encode, hmac_bytes};

/// Kind of client stream forwarded to its session owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForwardKind {
    /// Session WebSocket (`/v1/sessions/{id}/stream`).
    SessionStream,
    /// Recording WebSocket (`/v1/recordings/{id}/stream`).
    RecordingStream,
    /// Conversation WebSocket (`/v1/conversations/{id}/stream`).
    ConversationStream,
}

/// Header of one gateway-to-owner stream forward request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardRequestHeader {
    /// Caller-chosen request identifier for logs/audit.
    pub request_id: String,
    /// Which client stream is being forwarded.
    pub kind: ForwardKind,
    /// Durable tenant identifier.
    pub tenant_id: String,
    /// Durable app identifier.
    pub app_id: String,
    /// Durable session/recording/conversation identifier.
    pub resource_id: String,
    /// Durable event cursor requested by the client.
    #[serde(default)]
    pub after: i64,
    /// Absolute credential expiry in Unix milliseconds, when the grant expires.
    #[serde(default)]
    pub expires_at_ms: Option<u64>,
    /// Optional user reference from the caller's grant for quota accounting.
    #[serde(default)]
    pub user_ref: Option<String>,
}

/// Structured refusal returned before a forward stream is accepted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "refusal", rename_all = "snake_case")]
pub enum ForwardRefusal {
    /// The sender is not admitted by allowlist or shared secret.
    Unauthorized {
        /// Sender that failed admission.
        requester: NodeId,
    },
    /// The shared-secret admission proof did not match.
    InvalidProof {
        /// Sender that presented the invalid proof.
        requester: NodeId,
    },
    /// The request header was malformed or exceeded limits.
    InvalidRequest {
        /// Explanation.
        reason: String,
    },
    /// The owner cannot currently serve the requested stream.
    Unavailable {
        /// Explanation.
        reason: String,
    },
    /// The owner is already at its concurrent forward connection limit.
    Overloaded,
}

/// One framed WebSocket message relayed over a forward connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForwardFrame {
    /// Text WebSocket frame.
    Text(String),
    /// Binary WebSocket frame.
    Binary(Bytes),
    /// Close frame with optional status code and reason.
    Close {
        /// WebSocket close code.
        code: Option<u16>,
        /// Close reason.
        reason: String,
    },
    /// Ping payload.
    Ping(Bytes),
    /// Pong payload.
    Pong(Bytes),
}

/// Limits enforced by a forwarding owner.
#[derive(Debug, Clone)]
pub struct ForwardLimits {
    /// Maximum serialized request header size.
    pub max_header_bytes: usize,
    /// Maximum single forwarded frame payload.
    pub max_frame_bytes: usize,
    /// Capacity of bounded channels used for backpressure.
    pub channel_capacity: usize,
    /// Maximum concurrent forward connections.
    pub max_connections: usize,
    /// Time allowed to complete the request/accept handshake.
    pub handshake_timeout: Duration,
    /// Idle limit reset by any frame in either direction.
    pub idle_timeout: Duration,
}

impl Default for ForwardLimits {
    fn default() -> Self {
        Self {
            max_header_bytes: 64 * 1024,
            max_frame_bytes: 1024 * 1024,
            channel_capacity: 8,
            max_connections: 64,
            handshake_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(300),
        }
    }
}

/// Cloneable sender side of a bounded forward frame channel.
#[derive(Clone)]
pub struct ForwardSender {
    tx: mpsc::Sender<Result<ForwardFrame, ClusterError>>,
}

impl ForwardSender {
    pub(crate) fn new(tx: mpsc::Sender<Result<ForwardFrame, ClusterError>>) -> Self {
        Self { tx }
    }

    /// Queues one frame, applying backpressure when the channel is full.
    ///
    /// # Errors
    ///
    /// Returns a runtime error when the forward connection closed.
    pub async fn send(&self, frame: ForwardFrame) -> Result<(), ClusterError> {
        self.tx
            .send(Ok(frame))
            .await
            .map_err(|_| ClusterError::Runtime("forward connection closed".into()))
    }
}

/// Receiver side of a bounded forward frame channel.
pub struct ForwardReceiver {
    rx: mpsc::Receiver<Result<ForwardFrame, ClusterError>>,
}

impl ForwardReceiver {
    pub(crate) fn new(rx: mpsc::Receiver<Result<ForwardFrame, ClusterError>>) -> Self {
        Self { rx }
    }

    /// Receives the next frame or connection error.
    pub async fn recv(&mut self) -> Option<Result<ForwardFrame, ClusterError>> {
        self.rx.recv().await
    }
}

/// Bounded bidirectional frame channels handed to a forward handler.
pub struct ForwardIo {
    /// Sends frames back to the requesting gateway.
    pub sender: ForwardSender,
    /// Receives frames from the requesting gateway.
    pub receiver: ForwardReceiver,
}

/// Handler running on the owner node for one forwarded stream.
#[async_trait]
pub trait ForwardHandler: Send + Sync {
    /// Checks whether this owner accepts `header` from `requester` before sending frames.
    async fn accept(
        &self,
        requester: &NodeId,
        header: &ForwardRequestHeader,
    ) -> Result<(), ForwardRefusal>;

    /// Runs the stream handler using `io` until the client closes or the handler finishes.
    async fn run(
        &self,
        requester: NodeId,
        header: ForwardRequestHeader,
        io: ForwardIo,
    ) -> Result<(), ClusterError>;
}

/// Forwarding wiring for a cluster node.
#[derive(Clone)]
pub struct ForwardRuntime {
    /// Local handler that serves forwarded client streams.
    pub handler: Arc<dyn ForwardHandler>,
    /// Header/frame/concurrency/time limits.
    pub limits: ForwardLimits,
}

impl ForwardRuntime {
    /// Creates forwarding wiring with default limits.
    #[must_use]
    pub fn new(handler: Arc<dyn ForwardHandler>) -> Self {
        Self {
            handler,
            limits: ForwardLimits::default(),
        }
    }
}

/// Forward service hosted by one cluster node.
#[derive(Clone)]
pub struct ForwardService {
    node_id: NodeId,
    admission: AdmissionPolicy,
    handler: Arc<dyn ForwardHandler>,
    limits: ForwardLimits,
    connections: Arc<Semaphore>,
    front_door: Arc<Semaphore>,
}

impl ForwardService {
    /// Creates a forward service for one node.
    #[must_use]
    pub fn new(
        node_id: NodeId,
        admission: AdmissionPolicy,
        handler: Arc<dyn ForwardHandler>,
        limits: ForwardLimits,
    ) -> Self {
        let max_connections = limits.max_connections.max(1);
        Self {
            node_id,
            admission,
            handler,
            limits,
            connections: Arc::new(Semaphore::new(max_connections)),
            // Bounds pre-handshake/overflow tasks separately from admitted active
            // connections so excess peers cannot spawn unbounded read tasks.
            front_door: Arc::new(Semaphore::new(max_connections.saturating_mul(2))),
        }
    }

    pub(crate) fn try_connection(&self) -> Option<OwnedSemaphorePermit> {
        self.connections.clone().try_acquire_owned().ok()
    }

    pub(crate) fn try_front_door(&self) -> Option<OwnedSemaphorePermit> {
        self.front_door.clone().try_acquire_owned().ok()
    }

    /// Returns this node's identifier.
    #[must_use]
    pub fn node_id(&self) -> &NodeId {
        &self.node_id
    }

    /// Returns the configured limits.
    #[must_use]
    pub fn limits(&self) -> &ForwardLimits {
        &self.limits
    }

    /// Returns the admission policy enforced for forwarded streams.
    #[must_use]
    pub fn admission(&self) -> &AdmissionPolicy {
        &self.admission
    }

    pub(crate) fn verify_admission(
        &self,
        requester: &NodeId,
        header: &ForwardRequestHeader,
        proof: Option<&str>,
    ) -> Result<(), ForwardRefusal> {
        if requester != &self.node_id {
            verify_forward_admission(&self.admission, requester, header, proof)?;
        }
        Ok(())
    }

    /// Validates admission, header limits, and handler acceptance.
    ///
    /// # Errors
    ///
    /// Returns a structured [`ForwardRefusal`] before any handler frames flow.
    pub async fn accept(
        &self,
        requester: NodeId,
        header: ForwardRequestHeader,
        proof: Option<String>,
    ) -> Result<(), ForwardRefusal> {
        self.verify_admission(&requester, &header, proof.as_deref())?;
        let encoded =
            serde_json::to_vec(&header).map_err(|error| ForwardRefusal::InvalidRequest {
                reason: error.to_string(),
            })?;
        if encoded.len() > self.limits.max_header_bytes {
            return Err(ForwardRefusal::InvalidRequest {
                reason: format!(
                    "forward header exceeds {} bytes",
                    self.limits.max_header_bytes
                ),
            });
        }
        if header.request_id.trim().is_empty() {
            return Err(ForwardRefusal::InvalidRequest {
                reason: "forward request id must not be empty".into(),
            });
        }
        self.handler.accept(&requester, &header).await
    }

    pub(crate) fn handler(&self) -> Arc<dyn ForwardHandler> {
        self.handler.clone()
    }
}

fn forward_proof_body(
    requester: &NodeId,
    header: &ForwardRequestHeader,
) -> Result<Vec<u8>, ClusterError> {
    let encoded = serde_json::to_vec(header)
        .map_err(|error| ClusterError::MalformedMessage(error.to_string()))?;
    let mut body = Vec::with_capacity(16 + requester.as_str().len() + encoded.len());
    body.extend_from_slice(b"sap-forward-v1\0");
    body.extend_from_slice(requester.as_str().as_bytes());
    body.push(0);
    body.extend_from_slice(&encoded);
    Ok(body)
}

/// Computes the shared-secret admission proof for one forward request, when configured.
#[must_use]
pub fn forward_proof(
    admission: &AdmissionPolicy,
    requester: &NodeId,
    header: &ForwardRequestHeader,
) -> Option<String> {
    let secret = admission.join_secret()?;
    let body = forward_proof_body(requester, header).ok()?;
    Some(hex_encode(&hmac_bytes(secret, &body)))
}

fn verify_forward_admission(
    admission: &AdmissionPolicy,
    requester: &NodeId,
    header: &ForwardRequestHeader,
    proof: Option<&str>,
) -> Result<(), ForwardRefusal> {
    if admission.allowed_peers().contains(requester) {
        return Ok(());
    }
    if admission.join_secret().is_none() {
        return Err(ForwardRefusal::Unauthorized {
            requester: requester.clone(),
        });
    }
    let Some(proof) = proof else {
        return Err(ForwardRefusal::Unauthorized {
            requester: requester.clone(),
        });
    };
    let body =
        forward_proof_body(requester, header).map_err(|error| ForwardRefusal::InvalidRequest {
            reason: error.to_string(),
        })?;
    admission
        .admit(requester, &body, Some(proof))
        .map_err(|_| ForwardRefusal::InvalidProof {
            requester: requester.clone(),
        })
}
