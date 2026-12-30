//! Iroh-based clustering, automatic model placement, and session affinity.
//!
//! Gossip carries only node advertisements (hardware, loaded models, load, and desired
//! model requirements), placement, and session routing metadata. Durable work, sessions,
//! and transcripts remain in Postgres, and model weights continue to be fetched directly
//! from S3 by every node.

mod capacity;
mod discovery;
mod error;
mod forward;
mod forward_wire;
mod id;
mod metrics;
mod placement;
mod remote;
mod remote_wire;
mod routing;
mod runtime;
mod session;
mod state;

pub use capacity::{CapacityLease, CapacityRefused, CapacityTracker, FreeCapacity, WorkKind};
pub use discovery::{DiscoveryResolver, DnsDiscovery, ServiceTarget};
pub use error::ClusterError;
pub use forward::{
    ForwardFrame, ForwardHandler, ForwardIo, ForwardKind, ForwardLimits, ForwardReceiver,
    ForwardRefusal, ForwardRequestHeader, ForwardRuntime, ForwardSender, ForwardService,
    forward_proof,
};
pub use forward_wire::{FORWARD_ALPN, ForwardConnection, open_forward};
pub use id::{ModelKey, NodeId, PeerSeed, node_identity};
pub use metrics::{ClusterMetrics, ModelMetrics};
pub use placement::{
    Placement, PlacementPlan, RebalancePlan, compute_placement, rebalance_for_local,
};
pub use remote::{
    ComplianceGate, ComplianceLevel, ComplianceProfile, RemoteAccept, RemoteAccepted,
    RemoteAcceptedConnection, RemoteAuditRecord, RemoteAuditSink, RemoteCallStart, RemoteClient,
    RemoteClientConfig, RemoteCluster, RemoteCompleted, RemoteCompletion, RemoteCompliance,
    RemoteEventStream, RemoteExecution, RemoteFailure, RemoteInputStream, RemoteLimits, RemoteOpen,
    RemoteOutput, RemoteRefusal, RemoteRequestHeader, RemoteServerEvent, RemoteService,
    RemoteTransport, StaticCompliance, StepHandler, StepKind, remote_proof,
};
pub use remote_wire::{IrohRemoteTransport, REMOTE_ALPN, REMOTE_MAX_FRAME_BYTES};
pub use routing::{RouteChoice, free_slots_for, route_and_try, route_work};
pub use runtime::{
    ClusterHandle, ClusterOptions, ClusterRelayMode, LocalUpdate, ModelHost, PeerDiscovery,
    RemoteRuntime, StaticDiscovery, local_rebalance_actions, start_cluster, unix_ms,
};
pub use session::{SessionRoute, SessionRouter};
pub use state::{
    AdmissionPolicy, ClusterEnvelope, ClusterMessage, ClusterState, GpuDevice, Hardware,
    ModelPolicy, ModelRequirements, NodeAdvertisement, NodeLoad, ReceiveOutcome, ReplicaCount,
};
