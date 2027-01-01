//! Errors produced by clustering, admission, placement, and routing.

use crate::forward::ForwardRefusal;
use crate::id::NodeId;
use crate::remote::{RemoteFailure, RemoteRefusal};

/// A clustering configuration, transport, admission, or routing failure.
#[derive(Debug, thiserror::Error)]
pub enum ClusterError {
    /// A node identifier is not a safe identifier.
    #[error("invalid node id: {0}")]
    InvalidNodeId(String),
    /// A seed peer or discovery entry could not be parsed.
    #[error("invalid cluster peer '{value}': {reason}")]
    InvalidPeer {
        /// The rejected peer string.
        value: String,
        /// Why it was rejected.
        reason: String,
    },
    /// Cluster configuration is incomplete or contradictory.
    #[error("invalid cluster configuration: {0}")]
    InvalidConfig(String),
    /// A peer is not admitted by the allowlist or shared secret.
    #[error("peer '{0}' is not admitted to this cluster")]
    UnknownPeer(NodeId),
    /// A cluster message was not signed by the claimed sender.
    #[error("invalid signature on cluster message from '{0}'")]
    InvalidSignature(NodeId),
    /// A shared-secret admission proof was missing or invalid.
    #[error("invalid admission proof from '{0}'")]
    InvalidProof(NodeId),
    /// A cluster message sender did not match its advertisement.
    #[error("cluster message sender '{sender}' does not match advertisement node '{advertised}'")]
    SenderMismatch {
        /// Envelope sender.
        sender: NodeId,
        /// Node named in the advertisement.
        advertised: NodeId,
    },
    /// A cluster message could not be decoded or encoded.
    #[error("malformed cluster message: {0}")]
    MalformedMessage(String),
    /// The iroh transport or gossip protocol failed.
    #[error("cluster transport failed: {0}")]
    Runtime(String),
    /// No healthy eligible node can host a session.
    #[error("no healthy node is available for session '{0}'")]
    NoHealthyNode(String),
    /// A receiving node refused work because its free capacity was exhausted.
    #[error("node '{0}' refused work because it is full")]
    NodeFull(NodeId),
    /// Every suitable node refused work because it was full.
    #[error("all suitable nodes refused work for '{0}'")]
    AllNodesFull(String),
    /// A remote node refused a remote execution request.
    #[error("node '{node}' refused remote request: {refusal:?}")]
    RemoteRefused {
        /// Node that refused the request.
        node: NodeId,
        /// Structured refusal reason.
        refusal: RemoteRefusal,
    },
    /// A remote node failed an accepted remote execution request.
    #[error("node '{node}' failed remote request: {failure:?}")]
    RemoteFailed {
        /// Node where execution failed.
        node: NodeId,
        /// Structured failure reason.
        failure: RemoteFailure,
    },
    /// A remote request attempt exceeded its time limit.
    #[error("remote request '{request_id}' to '{node}' timed out")]
    RemoteTimeout {
        /// Node that did not answer in time.
        node: NodeId,
        /// Request identifier reused for retries.
        request_id: String,
    },
    /// A remote request exceeded a configured byte limit.
    #[error("remote request exceeded its limit of {limit} bytes")]
    RemoteLimit {
        /// Limit that was exceeded.
        limit: u64,
    },
    /// A remote request was cancelled or its input stream was truncated.
    #[error("remote request was cancelled")]
    RemoteCancelled,
    /// A forwarding owner refused the stream before it was accepted.
    #[error("node '{node}' refused forward request: {refusal:?}")]
    ForwardRefused {
        /// Node that refused the stream.
        node: NodeId,
        /// Structured refusal reason.
        refusal: ForwardRefusal,
    },
    /// A forwarding connection could not be established or was unavailable.
    #[error("forward connection to '{node}' unavailable: {reason}")]
    ForwardUnavailable {
        /// Target owner node.
        node: NodeId,
        /// Explanation.
        reason: String,
    },
}
