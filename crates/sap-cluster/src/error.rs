//! Errors produced by clustering, admission, placement, and routing.

use crate::id::NodeId;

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
}
