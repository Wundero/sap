//! Remote model-step execution over dedicated encrypted iroh connections.
//!
//! Gossip carries only advertisements and routing metadata; request headers, audio,
//! outputs, and audit attribution travel over the separate remote protocol transport.
//! Each request has an id, a server-side execution limit, and bounded streams so
//! retries are idempotent and a slow peer cannot exhaust memory.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};

use crate::capacity::{CapacityLease, CapacityTracker, WorkKind};
use crate::error::ClusterError;
use crate::id::{ModelKey, NodeId};
use crate::placement::PlacementPlan;
use crate::routing::route_work;
use crate::state::{AdmissionPolicy, ClusterState, hex_encode, hmac_bytes};

/// Kind of model step that can run on a remote node.
///
/// These are semantic step kinds; scheduling and free-slot capacity continue to use
/// [`WorkKind`] so #147 scheduling classes and #146 model backends can be mapped onto
/// the same protocol without changing its wire format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    /// Live streaming transcription.
    LiveTranscription,
    /// Batch clip transcription.
    BatchClips,
    /// Speaker diarization.
    Diarization,
    /// Word-level timing.
    WordTiming,
}

/// Compliance handling level for a model step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComplianceLevel {
    /// Node-local processing only.
    Local,
    /// Operator-controlled processing with no third party.
    Private,
    /// Third-party processing covered by a BAA.
    Baa,
    /// No additional handling restrictions.
    Open,
}

/// Effective compliance constraints required by one remote request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RemoteCompliance {
    /// Loosest backend level permitted by the request.
    pub level: ComplianceLevel,
    /// Whether input or output must not be retained beyond the request.
    pub zero_retention: bool,
    /// Whether processing outside the local jurisdiction is permitted.
    pub allow_foreign_residency: bool,
}

impl RemoteCompliance {
    /// Defaults implied by a compliance level.
    #[must_use]
    pub const fn for_level(level: ComplianceLevel) -> Self {
        match level {
            ComplianceLevel::Local | ComplianceLevel::Private => Self {
                level,
                zero_retention: true,
                allow_foreign_residency: false,
            },
            ComplianceLevel::Baa => Self {
                level,
                zero_retention: false,
                allow_foreign_residency: false,
            },
            ComplianceLevel::Open => Self {
                level,
                zero_retention: false,
                allow_foreign_residency: true,
            },
        }
    }

    /// Checks an executing node's declared backend profile against these requirements.
    ///
    /// # Errors
    ///
    /// Returns a human-readable reason when the profile does not satisfy the requirements.
    pub fn permits(&self, profile: &ComplianceProfile) -> Result<(), String> {
        if profile.level > self.level {
            return Err(format!(
                "backend compliance level '{:?}' is looser than the request's '{:?}' level",
                profile.level, self.level
            ));
        }
        if self.zero_retention && !profile.zero_retention {
            return Err("backend retains data but the request requires zero retention".into());
        }
        if !self.allow_foreign_residency && profile.foreign_residency {
            return Err("backend allows foreign residency but the request forbids it".into());
        }
        Ok(())
    }
}

/// Declared handling profile of the backend on the node that will execute a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ComplianceProfile {
    /// Backend compliance level.
    pub level: ComplianceLevel,
    /// Whether the backend promises not to retain input or output.
    pub zero_retention: bool,
    /// Whether the backend may process or store data outside local jurisdiction.
    pub foreign_residency: bool,
}

impl ComplianceProfile {
    /// Profile for local in-process inference.
    #[must_use]
    pub const fn local() -> Self {
        Self {
            level: ComplianceLevel::Local,
            zero_retention: true,
            foreign_residency: false,
        }
    }

    /// Conservative profile for an executor whose handling is unknown.
    #[must_use]
    pub const fn unknown_remote() -> Self {
        Self {
            level: ComplianceLevel::Open,
            zero_retention: false,
            foreign_residency: true,
        }
    }
}

/// Header of one remote step request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteRequestHeader {
    /// Idempotency identifier chosen by the sender and reused on retries.
    pub request_id: String,
    /// Scheduling work class used for capacity and routing.
    pub work_kind: WorkKind,
    /// Semantic model step to execute.
    pub step: StepKind,
    /// Models required by this step. Steps may name different nodes than the session's
    /// other steps.
    pub required_models: Vec<ModelKey>,
    /// Compliance requirements supplied by the originating work.
    pub compliance: RemoteCompliance,
}

impl RemoteRequestHeader {
    /// Creates a request header.
    #[must_use]
    pub fn new(
        request_id: impl Into<String>,
        work_kind: WorkKind,
        step: StepKind,
        required_models: Vec<ModelKey>,
        compliance: RemoteCompliance,
    ) -> Self {
        Self {
            request_id: request_id.into(),
            work_kind,
            step,
            required_models,
            compliance,
        }
    }
}

/// Structured refusal returned before a receiver accepts input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "refusal", rename_all = "snake_case")]
pub enum RemoteRefusal {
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
    /// The request header was malformed.
    InvalidRequest {
        /// Explanation.
        reason: String,
    },
    /// The same requester reused a request id with a different header.
    RequestConflict {
        /// Conflicting request identifier.
        request_id: String,
    },
    /// The executing node's backend compliance profile was rejected.
    ComplianceDenied {
        /// Explanation from the compliance gate.
        reason: String,
    },
    /// No capacity slot is free for the model and work kind.
    NodeFull {
        /// Model without a free slot, when known.
        model: Option<ModelKey>,
        /// Work kind requested.
        kind: WorkKind,
    },
    /// The receiver is already running its maximum concurrent requests.
    Overloaded,
}

impl RemoteRefusal {
    /// Returns whether the sender may retry the same request id on another node.
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::NodeFull { .. } | Self::Overloaded | Self::ComplianceDenied { .. }
        )
    }
}

/// Structured failure after a request has been accepted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RemoteFailure {
    /// Input, output, or a frame exceeded a configured limit.
    PayloadTooLarge {
        /// Limit that was exceeded.
        limit: u64,
    },
    /// Execution exceeded its time limit.
    Timeout,
    /// The audit sink rejected or failed to record the execution.
    Audit {
        /// Explanation.
        message: String,
    },
    /// The executing handler returned an error.
    Execution {
        /// Explanation.
        message: String,
    },
    /// The remote protocol could not continue.
    Protocol {
        /// Explanation.
        message: String,
    },
    /// The client disconnected or cancelled before completion.
    Cancelled,
}

impl fmt::Display for RemoteFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PayloadTooLarge { limit } => write!(formatter, "payload exceeded {limit} bytes"),
            Self::Timeout => formatter.write_str("execution timed out"),
            Self::Audit { message } => write!(formatter, "audit failed: {message}"),
            Self::Execution { message } => write!(formatter, "execution failed: {message}"),
            Self::Protocol { message } => write!(formatter, "protocol error: {message}"),
            Self::Cancelled => formatter.write_str("execution cancelled"),
        }
    }
}

/// Immutable record of one executed remote step, naming the executing node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteAuditRecord {
    /// Request identifier.
    pub request_id: String,
    /// Node that asked for the step.
    pub requester: NodeId,
    /// Node that executed the step.
    pub executor: NodeId,
    /// Scheduling work class.
    pub work_kind: WorkKind,
    /// Step that ran.
    pub step: StepKind,
    /// Models involved.
    pub models: Vec<ModelKey>,
    /// Compliance requirements applied.
    pub compliance: RemoteCompliance,
    /// Whether execution completed successfully.
    pub succeeded: bool,
    /// Failure message when execution failed.
    #[serde(default)]
    pub error: Option<String>,
}

/// Gate checked on the node that will execute a step before its slot is consumed.
#[async_trait]
pub trait ComplianceGate: Send + Sync {
    /// Checks whether this node's backend may run `request` for `executor`.
    async fn check(&self, request: &RemoteRequestHeader, executor: &NodeId) -> Result<(), String>;
}

/// Static compliance gate for a node with one declared backend profile.
#[derive(Debug, Clone, Copy)]
pub struct StaticCompliance {
    /// Profile of the backend that will execute the step.
    pub profile: ComplianceProfile,
}

#[async_trait]
impl ComplianceGate for StaticCompliance {
    async fn check(&self, request: &RemoteRequestHeader, _executor: &NodeId) -> Result<(), String> {
        request.compliance.permits(&self.profile)
    }
}

/// Sink that records audit entries for executed steps, including the executing node.
#[async_trait]
pub trait RemoteAuditSink: Send + Sync {
    /// Records one completed or failed execution.
    async fn record(&self, record: RemoteAuditRecord) -> Result<(), String>;
}

/// Stream of input bytes for one request.
pub type RemoteInputStream =
    Pin<Box<dyn Stream<Item = Result<Bytes, ClusterError>> + Send + 'static>>;

#[derive(Clone, Debug)]
struct Activity {
    last: Arc<Mutex<Instant>>,
}

impl Activity {
    fn new() -> Self {
        Self {
            last: Arc::new(Mutex::new(Instant::now())),
        }
    }

    fn touch(&self) {
        *lock_mutex(&self.last) = Instant::now();
    }

    fn elapsed(&self) -> Duration {
        lock_mutex(&self.last).elapsed()
    }
}

/// Bounded output writer handed to a step handler.
pub struct RemoteOutput {
    tx: mpsc::Sender<Bytes>,
    remaining: Option<u64>,
    max_output_bytes: u64,
    max_chunk_bytes: usize,
}

impl RemoteOutput {
    /// Sends one result chunk, enforcing output size and chunk limits.
    ///
    /// # Errors
    ///
    /// Returns [`ClusterError::RemoteLimit`] when a chunk or total output exceeds a limit,
    /// or a runtime error when the request was cancelled.
    pub async fn send(&mut self, chunk: Bytes) -> Result<(), ClusterError> {
        if chunk.len() > self.max_chunk_bytes {
            return Err(ClusterError::RemoteLimit {
                limit: u64::try_from(self.max_chunk_bytes).unwrap_or(u64::MAX),
            });
        }
        let len = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
        if let Some(remaining) = self.remaining.as_mut() {
            if len > *remaining {
                return Err(ClusterError::RemoteLimit {
                    limit: self.max_output_bytes,
                });
            }
            *remaining -= len;
        }
        self.tx
            .send(chunk)
            .await
            .map_err(|_| ClusterError::Runtime("remote output closed".into()))
    }
}

/// Local/remote handler for one kind of model step.
///
/// Server-side #146 backends implement this trait; the handler reads a bounded input
/// stream, writes bounded output chunks, and returns when the step finishes. It must
/// propagate input stream errors so overload and size failures abort the request.
#[async_trait]
pub trait StepHandler: Send + Sync {
    /// Runs one step for `header`.
    async fn execute(
        &self,
        header: RemoteRequestHeader,
        input: RemoteInputStream,
        output: RemoteOutput,
    ) -> Result<(), ClusterError>;
}

/// Memory, stream, and time limits applied by a remote receiving node.
#[derive(Debug, Clone)]
pub struct RemoteLimits {
    /// Maximum serialized request header size.
    pub max_header_bytes: usize,
    /// Maximum single input/output chunk size.
    pub max_chunk_bytes: usize,
    /// Maximum total input bytes per request.
    pub max_input_bytes: u64,
    /// Maximum total output bytes for non-live requests.
    pub max_output_bytes: u64,
    /// Maximum total retained dedup cache bytes across completed requests.
    pub max_cached_bytes: usize,
    /// Maximum concurrently accepted requests on one node.
    pub max_in_flight: usize,
    /// Maximum concurrent protocol connections, including unauthenticated ones.
    pub max_connections: usize,
    /// Capacity of internal bounded channels.
    pub channel_capacity: usize,
    /// Total execution limit for batch-style steps.
    pub request_timeout: Duration,
    /// Idle activity limit for long live streams.
    pub live_timeout: Duration,
    /// Time allowed to read a request header after opening a connection.
    pub handshake_timeout: Duration,
    /// Maximum time to wait for the audit sink after execution releases capacity.
    pub audit_timeout: Duration,
    /// Maximum time to deliver the final event to a client after execution.
    pub finalize_timeout: Duration,
    /// Maximum completed request IDs retained for idempotency.
    pub max_dedup_entries: usize,
    /// How long completed request IDs remain cached.
    pub dedup_ttl: Duration,
}

impl Default for RemoteLimits {
    fn default() -> Self {
        Self {
            max_header_bytes: 64 * 1024,
            max_chunk_bytes: 64 * 1024,
            max_input_bytes: 64 * 1024 * 1024,
            max_output_bytes: 16 * 1024 * 1024,
            max_cached_bytes: 64 * 1024 * 1024,
            max_in_flight: 8,
            max_connections: 64,
            channel_capacity: 8,
            request_timeout: Duration::from_secs(30),
            live_timeout: Duration::from_secs(300),
            handshake_timeout: Duration::from_secs(10),
            audit_timeout: Duration::from_secs(5),
            finalize_timeout: Duration::from_secs(5),
            max_dedup_entries: 1_024,
            dedup_ttl: Duration::from_secs(300),
        }
    }
}

impl RemoteLimits {
    /// Returns the execution time limit for a request header.
    #[must_use]
    pub fn timeout_for(&self, header: &RemoteRequestHeader) -> Duration {
        if header.step == StepKind::LiveTranscription || header.work_kind == WorkKind::Live {
            self.live_timeout
        } else {
            self.request_timeout
        }
    }
}

/// Event emitted by an executing or replayed remote request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteServerEvent {
    /// One output chunk.
    Output(Bytes),
    /// Final completion metadata and audit record.
    Completed(RemoteCompletion),
}

/// Successful completion metadata for one remote request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteCompletion {
    /// Node that executed the request.
    pub executor: NodeId,
    /// Audit record naming the executing node.
    pub audit: RemoteAuditRecord,
}

/// Stream of remote execution events.
pub struct RemoteEventStream {
    rx: mpsc::Receiver<Result<RemoteServerEvent, RemoteFailure>>,
}

impl RemoteEventStream {
    pub(crate) fn from_receiver(
        rx: mpsc::Receiver<Result<RemoteServerEvent, RemoteFailure>>,
    ) -> Self {
        Self { rx }
    }

    /// Receives the next event.
    pub async fn recv(&mut self) -> Option<Result<RemoteServerEvent, RemoteFailure>> {
        self.rx.recv().await
    }
}

impl Stream for RemoteEventStream {
    type Item = Result<RemoteServerEvent, RemoteFailure>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

impl fmt::Debug for RemoteEventStream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RemoteEventStream")
            .finish_non_exhaustive()
    }
}

/// Result of accepting a remote request before input is consumed.
pub enum RemoteAccept {
    /// Request was refused; no capacity or audit was consumed.
    Refused(RemoteRefusal),
    /// A cached failure for an already-seen request ID.
    Failed(RemoteFailure),
    /// Request was accepted and holds a capacity lease until executed/dropped.
    Accepted(Box<RemoteAccepted>),
}

impl fmt::Debug for RemoteAccept {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(refusal) => formatter.debug_tuple("Refused").field(refusal).finish(),
            Self::Failed(failure) => formatter.debug_tuple("Failed").field(failure).finish(),
            Self::Accepted(accepted) => formatter
                .debug_tuple("Accepted")
                .field(&accepted.executor)
                .finish(),
        }
    }
}

/// Accepted request token holding capacity, in-flight, and idempotency reservations.
pub struct RemoteAccepted {
    executor: NodeId,
    requester: NodeId,
    header: RemoteRequestHeader,
    state: AcceptedState,
    lease: Option<CapacityLease>,
    permit: Option<OwnedSemaphorePermit>,
    guard: Option<DedupToken>,
}

enum AcceptedState {
    Run,
    Cached {
        output: Vec<Bytes>,
        completion: RemoteCompletion,
    },
}

impl RemoteAccepted {
    /// Returns the node that will execute the request.
    #[must_use]
    pub fn executor(&self) -> &NodeId {
        &self.executor
    }

    /// Returns the requester that owns this accepted request.
    #[must_use]
    pub fn requester(&self) -> &NodeId {
        &self.requester
    }

    /// Returns the accepted request header.
    #[must_use]
    pub fn header(&self) -> &RemoteRequestHeader {
        &self.header
    }
}

impl fmt::Debug for RemoteAccepted {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RemoteAccepted")
            .field("executor", &self.executor)
            .field("request_id", &self.header.request_id)
            .finish_non_exhaustive()
    }
}

/// Result of starting a request directly against one service (local or mock path).
pub enum RemoteCallStart {
    /// Request was refused before input was consumed; input is returned for retry.
    Refused {
        /// Structured refusal.
        refusal: RemoteRefusal,
        /// Untouched input stream.
        input: RemoteInputStream,
    },
    /// Cached failure or other pre-input failure; input is returned.
    Failed {
        /// Structured failure.
        failure: RemoteFailure,
        /// Untouched input stream.
        input: RemoteInputStream,
    },
    /// Request was accepted and its events stream started.
    Accepted {
        /// Node executing the request.
        executor: NodeId,
        /// Event stream ending with completion or failure.
        events: RemoteEventStream,
    },
}

impl fmt::Debug for RemoteCallStart {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused { refusal, .. } => {
                formatter.debug_tuple("Refused").field(refusal).finish()
            }
            Self::Failed { failure, .. } => formatter.debug_tuple("Failed").field(failure).finish(),
            Self::Accepted { executor, .. } => {
                formatter.debug_tuple("Accepted").field(executor).finish()
            }
        }
    }
}

/// Remote execution service hosted by one cluster node.
#[derive(Clone)]
pub struct RemoteService {
    node_id: NodeId,
    admission: AdmissionPolicy,
    capacity: Arc<CapacityTracker>,
    handler: Arc<dyn StepHandler>,
    compliance: Arc<dyn ComplianceGate>,
    audit: Arc<dyn RemoteAuditSink>,
    limits: RemoteLimits,
    dedup: Arc<Mutex<DedupState>>,
    in_flight: Arc<Semaphore>,
    connections: Arc<Semaphore>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct DedupKey {
    requester: NodeId,
    request_id: String,
}

struct DedupState {
    entries: HashMap<DedupKey, DedupEntry>,
    cached_bytes: usize,
    next_token: u64,
}

enum DedupEntry {
    InProgress {
        token_id: u64,
        header_hash: String,
        result: watch::Sender<Option<CachedResult>>,
    },
    Done {
        header_hash: String,
        cached: CachedResult,
        stored_at: Instant,
    },
}

#[derive(Clone)]
enum CachedResult {
    Completed {
        output: Vec<Bytes>,
        completion: RemoteCompletion,
    },
    Failed(RemoteFailure),
}

impl CachedResult {
    fn output_bytes(&self) -> usize {
        match self {
            Self::Completed { output, .. } => output.iter().map(Bytes::len).sum(),
            Self::Failed(_) => 0,
        }
    }
}

struct DedupToken {
    state: Arc<Mutex<DedupState>>,
    key: DedupKey,
    header_hash: String,
    token_id: u64,
    finished: bool,
}

impl DedupToken {
    fn finish(&mut self, cached: CachedResult, limits: &RemoteLimits) {
        self.finished = true;
        let mut state = lock_mutex(&self.state);
        let sender = match state.entries.get(&self.key) {
            Some(DedupEntry::InProgress {
                token_id,
                header_hash,
                result,
            }) if *token_id == self.token_id && header_hash == &self.header_hash => result.clone(),
            _ => return,
        };
        sender.send_replace(Some(cached.clone()));
        let bytes = cached.output_bytes();
        if bytes <= limits.max_cached_bytes {
            if let Some(DedupEntry::InProgress { result, .. }) = state.entries.remove(&self.key) {
                drop(result);
            }
            state.cached_bytes = state.cached_bytes.saturating_add(bytes);
            state.entries.insert(
                self.key.clone(),
                DedupEntry::Done {
                    header_hash: self.header_hash.clone(),
                    cached,
                    stored_at: Instant::now(),
                },
            );
            prune_dedup(&mut state, limits);
        } else {
            state.entries.remove(&self.key);
        }
    }
}

impl Drop for DedupToken {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let mut state = lock_mutex(&self.state);
        if let Some(DedupEntry::InProgress {
            token_id,
            header_hash,
            ..
        }) = state.entries.get(&self.key)
            && *token_id == self.token_id
            && header_hash == &self.header_hash
        {
            state.entries.remove(&self.key);
        }
    }
}

enum DedupLookup {
    Cached(CachedResult),
    Wait(watch::Receiver<Option<CachedResult>>),
    Reserved(u64),
    Conflict,
}

/// Completion returned to the requester after collecting all output chunks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteCompleted {
    /// Node that executed the request.
    pub node: NodeId,
    /// Whether execution happened on the local node.
    pub local: bool,
    /// Concatenated output bytes.
    pub output: Vec<u8>,
    /// Completion metadata including audit attribution.
    pub completion: RemoteCompletion,
}

impl RemoteService {
    /// Creates a remote service for one node.
    #[must_use]
    pub fn new(
        node_id: NodeId,
        admission: AdmissionPolicy,
        capacity: Arc<CapacityTracker>,
        handler: Arc<dyn StepHandler>,
        compliance: Arc<dyn ComplianceGate>,
        audit: Arc<dyn RemoteAuditSink>,
        limits: RemoteLimits,
    ) -> Self {
        let max_in_flight = limits.max_in_flight.max(1);
        let max_connections = limits.max_connections.max(1);
        Self {
            node_id,
            admission,
            capacity,
            handler,
            compliance,
            audit,
            limits,
            dedup: Arc::new(Mutex::new(DedupState {
                entries: HashMap::new(),
                cached_bytes: 0,
                next_token: 1,
            })),
            in_flight: Arc::new(Semaphore::new(max_in_flight)),
            connections: Arc::new(Semaphore::new(max_connections)),
        }
    }

    /// Reserves one protocol connection slot, refusing when too many are open.
    pub(crate) fn try_connection(&self) -> Option<OwnedSemaphorePermit> {
        self.connections.clone().try_acquire_owned().ok()
    }

    /// Returns this node's identifier.
    #[must_use]
    pub fn node_id(&self) -> &NodeId {
        &self.node_id
    }

    /// Returns the configured limits.
    #[must_use]
    pub fn limits(&self) -> &RemoteLimits {
        &self.limits
    }

    /// Returns the admission policy enforced for remote requests.
    #[must_use]
    pub fn admission(&self) -> &AdmissionPolicy {
        &self.admission
    }

    /// Checks admission, request validity, compliance, dedup, and capacity.
    pub async fn accept(
        &self,
        requester: NodeId,
        header: RemoteRequestHeader,
        proof: Option<String>,
    ) -> RemoteAccept {
        if requester != self.node_id
            && let Err(refusal) =
                verify_remote_admission(&self.admission, &requester, &header, proof.as_deref())
        {
            return RemoteAccept::Refused(refusal);
        }
        if let Err(reason) = validate_header(&header, &self.limits) {
            return RemoteAccept::Refused(RemoteRefusal::InvalidRequest { reason });
        }
        if let Err(reason) = self.compliance.check(&header, &self.node_id).await {
            return RemoteAccept::Refused(RemoteRefusal::ComplianceDenied { reason });
        }

        let key = DedupKey {
            requester: requester.clone(),
            request_id: header.request_id.clone(),
        };
        let header_hash = match header_fingerprint(&header) {
            Ok(hash) => hash,
            Err(error) => {
                return RemoteAccept::Refused(RemoteRefusal::InvalidRequest {
                    reason: error.to_string(),
                });
            }
        };
        let timeout = self.limits.timeout_for(&header);
        let deadline = tokio::time::Instant::now() + timeout;
        let token_id = loop {
            match self.reserve_or_lookup(&key, &header_hash) {
                DedupLookup::Cached(cached) => {
                    return self.accept_cached(requester.clone(), cached);
                }
                DedupLookup::Reserved(token_id) => break token_id,
                DedupLookup::Conflict => {
                    return RemoteAccept::Refused(RemoteRefusal::RequestConflict {
                        request_id: header.request_id.clone(),
                    });
                }
                DedupLookup::Wait(mut rx) => {
                    let waited = tokio::time::timeout_at(deadline, async {
                        loop {
                            let cached = rx.borrow().clone();
                            if let Some(cached) = cached {
                                return Some(cached);
                            }
                            if rx.changed().await.is_err() {
                                return None;
                            }
                        }
                    })
                    .await;
                    match waited {
                        Ok(Some(cached)) => {
                            return self.accept_cached(requester.clone(), cached);
                        }
                        Ok(None) => continue,
                        Err(_) => return RemoteAccept::Failed(RemoteFailure::Timeout),
                    }
                }
            }
        };

        let Ok(permit) = self.in_flight.clone().try_acquire_owned() else {
            self.abandon_reserved(&key, &header_hash, token_id);
            return RemoteAccept::Refused(RemoteRefusal::Overloaded);
        };
        let lease = match self
            .capacity
            .try_acquire(header.work_kind, &header.required_models)
        {
            Ok(lease) => lease,
            Err(refused) => {
                self.abandon_reserved(&key, &header_hash, token_id);
                drop(permit);
                return RemoteAccept::Refused(RemoteRefusal::NodeFull {
                    model: Some(refused.model),
                    kind: refused.kind,
                });
            }
        };
        RemoteAccept::Accepted(Box::new(RemoteAccepted {
            executor: self.node_id.clone(),
            requester,
            header,
            state: AcceptedState::Run,
            lease: Some(lease),
            permit: Some(permit),
            guard: Some(DedupToken {
                state: self.dedup.clone(),
                key,
                header_hash,
                token_id,
                finished: false,
            }),
        }))
    }

    /// Starts a request, returning an event stream after acceptance.
    pub async fn start(
        &self,
        requester: NodeId,
        header: RemoteRequestHeader,
        proof: Option<String>,
        input: RemoteInputStream,
    ) -> RemoteCallStart {
        match self.accept(requester, header, proof).await {
            RemoteAccept::Refused(refusal) => RemoteCallStart::Refused { refusal, input },
            RemoteAccept::Failed(failure) => RemoteCallStart::Failed { failure, input },
            RemoteAccept::Accepted(accepted) => {
                let executor = accepted.executor.clone();
                let events = self.execute(*accepted, input);
                RemoteCallStart::Accepted { executor, events }
            }
        }
    }

    /// Executes an accepted request and streams output events.
    #[must_use]
    pub fn execute(&self, accepted: RemoteAccepted, input: RemoteInputStream) -> RemoteEventStream {
        let (events_tx, events_rx) = mpsc::channel(self.limits.channel_capacity.max(1));
        let RemoteAccepted {
            executor,
            requester,
            header,
            state,
            lease,
            permit,
            guard,
        } = accepted;
        match state {
            AcceptedState::Cached { output, completion } => {
                let limits = self.limits.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let deadline = tokio::time::Instant::now() + limits.finalize_timeout;
                    for chunk in output {
                        if !send_bounded_event(
                            &events_tx,
                            Ok(RemoteServerEvent::Output(chunk)),
                            deadline,
                        )
                        .await
                        {
                            return;
                        }
                    }
                    let _ = send_bounded_event(
                        &events_tx,
                        Ok(RemoteServerEvent::Completed(completion)),
                        deadline,
                    )
                    .await;
                });
            }
            AcceptedState::Run => {
                let service = self.clone();
                let live = is_live_header(&header);
                let activity = Activity::new();
                let input = LimitedInput {
                    inner: input,
                    max_chunk_bytes: self.limits.max_chunk_bytes,
                    max_total_bytes: self.limits.max_input_bytes,
                    seen: 0,
                    failed: false,
                    activity: Some(activity.clone()),
                };
                let input: RemoteInputStream = Box::pin(input);
                tokio::spawn(async move {
                    let mut lease = lease;
                    let mut permit = permit;
                    let mut guard = guard;
                    let limits = service.limits.clone();
                    let (out_tx, mut out_rx) =
                        mpsc::channel::<Bytes>(limits.channel_capacity.max(1));
                    let output = RemoteOutput {
                        tx: out_tx,
                        remaining: if live {
                            None
                        } else {
                            Some(limits.max_output_bytes)
                        },
                        max_output_bytes: limits.max_output_bytes,
                        max_chunk_bytes: limits.max_chunk_bytes,
                    };
                    let node_id = executor.clone();
                    let request_id = header.request_id.clone();
                    let live_idle = live.then_some(limits.live_timeout);
                    let inner = async {
                        type BoxedStepFuture =
                            Pin<Box<dyn Future<Output = Result<(), ClusterError>> + Send>>;
                        let request = header.clone();
                        let handler = service.handler.clone();
                        let mut handler: Option<BoxedStepFuture> = Some(Box::pin(async move {
                            handler.execute(request, input, output).await
                        }));
                        let mut collected = Vec::new();
                        let mut pending: Option<Bytes> = None;
                        loop {
                            if let Some(chunk) = pending.take() {
                                let sleep = async {
                                    match live_idle {
                                        Some(idle) => {
                                            let elapsed = activity.elapsed();
                                            let remaining = idle.saturating_sub(elapsed);
                                            tokio::time::sleep(remaining).await;
                                        }
                                        None => std::future::pending::<()>().await,
                                    }
                                };
                                tokio::pin!(sleep);
                                let send_chunk = chunk.clone();
                                let send = send_output(&events_tx, &send_chunk);
                                tokio::pin!(send);
                                tokio::select! {
                                    result = &mut send => {
                                        if result.is_err() {
                                            return Err(ClusterError::RemoteCancelled);
                                        }
                                        activity.touch();
                                        if !live {
                                            collected.push(chunk);
                                        }
                                    }
                                    () = events_tx.closed() => {
                                        return Err(ClusterError::RemoteCancelled);
                                    }
                                    () = &mut sleep, if live_idle.is_some() => {
                                        if activity.elapsed() >= limits.live_timeout {
                                            return Err(ClusterError::RemoteTimeout {
                                                node: node_id.clone(),
                                                request_id: request_id.clone(),
                                            });
                                        }
                                        pending = Some(chunk);
                                    }
                                }
                                continue;
                            }
                            let sleep = async {
                                match live_idle {
                                    Some(idle) => {
                                        let elapsed = activity.elapsed();
                                        let remaining = idle.saturating_sub(elapsed);
                                        tokio::time::sleep(remaining).await;
                                    }
                                    None => std::future::pending::<()>().await,
                                }
                            };
                            tokio::pin!(sleep);
                            if let Some(future) = handler.as_mut() {
                                tokio::select! {
                                    completed = future.as_mut() => {
                                        handler = None;
                                        drop(lease.take());
                                        drop(permit.take());
                                        completed?;
                                    }
                                    chunk = out_rx.recv() => {
                                        if let Some(chunk) = chunk {
                                            pending = Some(chunk);
                                        }
                                    }
                                    () = events_tx.closed() => {
                                        return Err(ClusterError::RemoteCancelled);
                                    }
                                    () = &mut sleep, if live_idle.is_some() => {
                                        if activity.elapsed() >= limits.live_timeout {
                                            return Err(ClusterError::RemoteTimeout {
                                                node: node_id.clone(),
                                                request_id: request_id.clone(),
                                            });
                                        }
                                    }
                                }
                            } else {
                                tokio::select! {
                                    chunk = out_rx.recv() => {
                                        match chunk {
                                            Some(chunk) => pending = Some(chunk),
                                            None => break,
                                        }
                                    }
                                    () = events_tx.closed() => {
                                        return Err(ClusterError::RemoteCancelled);
                                    }
                                    () = &mut sleep, if live_idle.is_some() => {
                                        if activity.elapsed() >= limits.live_timeout {
                                            return Err(ClusterError::RemoteTimeout {
                                                node: node_id.clone(),
                                                request_id: request_id.clone(),
                                            });
                                        }
                                    }
                                }
                            }
                        }
                        Ok::<_, ClusterError>(collected)
                    };
                    let (collected, failure) = if live {
                        match inner.await {
                            Ok(collected) => (collected, None),
                            Err(error) => (Vec::new(), Some(map_handler_error(error))),
                        }
                    } else {
                        match tokio::time::timeout(limits.request_timeout, inner).await {
                            Ok(Ok(collected)) => (collected, None),
                            Ok(Err(error)) => (Vec::new(), Some(map_handler_error(error))),
                            Err(_) => (Vec::new(), Some(RemoteFailure::Timeout)),
                        }
                    };
                    // Capacity and in-flight slots cover execution only; audit and final
                    // delivery are bounded and must not keep other work waiting.
                    drop(lease.take());
                    drop(permit.take());
                    if failure
                        .as_ref()
                        .is_some_and(|failure| matches!(failure, RemoteFailure::Cancelled))
                    {
                        // Cancellation must not block retries behind the audit timeout.
                        drop(guard.take());
                    }
                    let mut audit_record = RemoteAuditRecord {
                        request_id: header.request_id.clone(),
                        requester: requester.clone(),
                        executor: executor.clone(),
                        work_kind: header.work_kind,
                        step: header.step,
                        models: header.required_models.clone(),
                        compliance: header.compliance,
                        succeeded: failure.is_none(),
                        error: failure.as_ref().map(ToString::to_string),
                    };
                    let audit_result = tokio::time::timeout(
                        limits.audit_timeout,
                        service.audit.record(audit_record.clone()),
                    )
                    .await;
                    let audit_error = match audit_result {
                        Ok(Ok(())) => None,
                        Ok(Err(message)) => Some(message),
                        Err(_) => Some("audit timed out".into()),
                    };
                    let failure = match (failure, audit_error) {
                        (Some(failure), _) => Some(failure),
                        (None, Some(message)) => {
                            audit_record.succeeded = false;
                            audit_record.error = Some(message.clone());
                            Some(RemoteFailure::Audit { message })
                        }
                        (None, None) => None,
                    };
                    if let Some(failure) = failure {
                        if matches!(failure, RemoteFailure::Cancelled) {
                            drop(guard.take());
                        } else if let Some(guard) = guard.as_mut() {
                            guard.finish(CachedResult::Failed(failure.clone()), &limits);
                        }
                        let _ = tokio::time::timeout(
                            limits.finalize_timeout,
                            events_tx.send(Err(failure)),
                        )
                        .await;
                    } else {
                        let completion = RemoteCompletion {
                            executor,
                            audit: audit_record,
                        };
                        if let Some(guard) = guard.as_mut() {
                            guard.finish(
                                CachedResult::Completed {
                                    output: if live { Vec::new() } else { collected },
                                    completion: completion.clone(),
                                },
                                &limits,
                            );
                        }
                        let _ = tokio::time::timeout(
                            limits.finalize_timeout,
                            events_tx.send(Ok(RemoteServerEvent::Completed(completion))),
                        )
                        .await;
                    }
                });
            }
        }
        RemoteEventStream { rx: events_rx }
    }

    fn accept_cached(&self, requester: NodeId, cached: CachedResult) -> RemoteAccept {
        match cached {
            CachedResult::Failed(failure) => RemoteAccept::Failed(failure),
            CachedResult::Completed { output, completion } => {
                let Ok(permit) = self.in_flight.clone().try_acquire_owned() else {
                    return RemoteAccept::Refused(RemoteRefusal::Overloaded);
                };
                RemoteAccept::Accepted(Box::new(RemoteAccepted {
                    executor: self.node_id.clone(),
                    requester,
                    header: RemoteRequestHeader {
                        request_id: completion.audit.request_id.clone(),
                        work_kind: completion.audit.work_kind,
                        step: completion.audit.step,
                        required_models: completion.audit.models.clone(),
                        compliance: completion.audit.compliance,
                    },
                    state: AcceptedState::Cached { output, completion },
                    lease: None,
                    permit: Some(permit),
                    guard: None,
                }))
            }
        }
    }

    fn reserve_or_lookup(&self, key: &DedupKey, header_hash: &str) -> DedupLookup {
        let mut state = lock_mutex(&self.dedup);
        prune_dedup(&mut state, &self.limits);
        match state.entries.get(key) {
            Some(DedupEntry::Done {
                header_hash: existing,
                cached,
                ..
            }) => {
                if existing == header_hash {
                    DedupLookup::Cached(cached.clone())
                } else {
                    DedupLookup::Conflict
                }
            }
            Some(DedupEntry::InProgress {
                header_hash: existing,
                result,
                ..
            }) => {
                if existing == header_hash {
                    DedupLookup::Wait(result.subscribe())
                } else {
                    DedupLookup::Conflict
                }
            }
            None => {
                let token_id = state.next_token;
                state.next_token = state.next_token.saturating_add(1);
                let (tx, _rx) = watch::channel(None);
                state.entries.insert(
                    key.clone(),
                    DedupEntry::InProgress {
                        token_id,
                        header_hash: header_hash.to_owned(),
                        result: tx,
                    },
                );
                DedupLookup::Reserved(token_id)
            }
        }
    }

    fn abandon_reserved(&self, key: &DedupKey, header_hash: &str, token_id: u64) {
        let mut state = lock_mutex(&self.dedup);
        if let Some(DedupEntry::InProgress {
            token_id: current,
            header_hash: existing,
            ..
        }) = state.entries.get(key)
            && *current == token_id
            && existing == header_hash
        {
            state.entries.remove(key);
        }
    }
}

async fn send_output(
    tx: &mpsc::Sender<Result<RemoteServerEvent, RemoteFailure>>,
    chunk: &Bytes,
) -> Result<(), ()> {
    tx.send(Ok(RemoteServerEvent::Output(chunk.clone())))
        .await
        .map_err(|_| ())
}

async fn send_bounded_event(
    tx: &mpsc::Sender<Result<RemoteServerEvent, RemoteFailure>>,
    event: Result<RemoteServerEvent, RemoteFailure>,
    deadline: tokio::time::Instant,
) -> bool {
    tokio::select! {
        result = tokio::time::timeout_at(deadline, tx.send(event)) => {
            matches!(result, Ok(Ok(())))
        }
        () = tx.closed() => false,
    }
}

fn map_handler_error(error: ClusterError) -> RemoteFailure {
    match error {
        ClusterError::RemoteLimit { limit } => RemoteFailure::PayloadTooLarge { limit },
        ClusterError::RemoteTimeout { .. } => RemoteFailure::Timeout,
        ClusterError::RemoteCancelled => RemoteFailure::Cancelled,
        other => RemoteFailure::Execution {
            message: other.to_string(),
        },
    }
}

fn is_live_header(header: &RemoteRequestHeader) -> bool {
    header.step == StepKind::LiveTranscription || header.work_kind == WorkKind::Live
}

fn header_fingerprint(header: &RemoteRequestHeader) -> Result<String, ClusterError> {
    let mut canonical = header.clone();
    canonical.required_models.sort();
    let bytes = serde_json::to_vec(&canonical)
        .map_err(|error| ClusterError::MalformedMessage(error.to_string()))?;
    let digest = Sha256::digest(&bytes);
    Ok(hex_encode(&digest))
}

fn lock_mutex<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn prune_dedup(state: &mut DedupState, limits: &RemoteLimits) {
    let now = Instant::now();
    let expired: Vec<DedupKey> = state
        .entries
        .iter()
        .filter_map(|(key, entry)| match entry {
            DedupEntry::Done { stored_at, .. }
                if now.saturating_duration_since(*stored_at) > limits.dedup_ttl =>
            {
                Some(key.clone())
            }
            _ => None,
        })
        .collect();
    for key in expired {
        remove_entry(state, &key);
    }
    let max_entries = limits.max_dedup_entries.max(1);
    while state.entries.len() > max_entries || state.cached_bytes > limits.max_cached_bytes {
        let oldest = state
            .entries
            .iter()
            .filter_map(|(key, entry)| match entry {
                DedupEntry::Done { stored_at, .. } => Some((key.clone(), *stored_at)),
                DedupEntry::InProgress { .. } => None,
            })
            .min_by_key(|(_, stored_at)| *stored_at)
            .map(|(key, _)| key);
        let Some(oldest) = oldest else {
            break;
        };
        remove_entry(state, &oldest);
    }
}

fn remove_entry(state: &mut DedupState, key: &DedupKey) {
    if let Some(entry) = state.entries.remove(key) {
        let bytes = match &entry {
            DedupEntry::Done { cached, .. } => cached.output_bytes(),
            DedupEntry::InProgress { .. } => 0,
        };
        state.cached_bytes = state.cached_bytes.saturating_sub(bytes);
    }
}

struct LimitedInput {
    inner: RemoteInputStream,
    max_chunk_bytes: usize,
    max_total_bytes: u64,
    seen: u64,
    failed: bool,
    activity: Option<Activity>,
}

impl Stream for LimitedInput {
    type Item = Result<Bytes, ClusterError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.failed {
            return Poll::Ready(None);
        }
        match this.inner.as_mut().poll_next(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Ready(Some(Err(error))) => {
                this.failed = true;
                Poll::Ready(Some(Err(error)))
            }
            Poll::Ready(Some(Ok(chunk))) => {
                if chunk.len() > this.max_chunk_bytes {
                    this.failed = true;
                    return Poll::Ready(Some(Err(ClusterError::RemoteLimit {
                        limit: u64::try_from(this.max_chunk_bytes).unwrap_or(u64::MAX),
                    })));
                }
                let len = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
                if this.seen.saturating_add(len) > this.max_total_bytes {
                    this.failed = true;
                    return Poll::Ready(Some(Err(ClusterError::RemoteLimit {
                        limit: this.max_total_bytes,
                    })));
                }
                this.seen = this.seen.saturating_add(len);
                if let Some(activity) = &this.activity {
                    activity.touch();
                }
                Poll::Ready(Some(Ok(chunk)))
            }
        }
    }
}

fn validate_header(header: &RemoteRequestHeader, limits: &RemoteLimits) -> Result<(), String> {
    let id = &header.request_id;
    let valid = !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    if !valid {
        return Err("request_id must be 1-128 safe identifier characters".into());
    }
    if header.required_models.is_empty() {
        return Err("model steps require at least one required model".into());
    }
    match header.step {
        StepKind::LiveTranscription if header.work_kind != WorkKind::Live => {
            return Err("live transcription requires the live work kind".into());
        }
        StepKind::BatchClips | StepKind::Diarization | StepKind::WordTiming
            if header.work_kind == WorkKind::Live =>
        {
            return Err("non-live steps cannot use the live work kind".into());
        }
        _ => {}
    }
    let encoded = serde_json::to_vec(header)
        .map_err(|error| format!("request header could not be encoded: {error}"))?;
    if encoded.len() > limits.max_header_bytes {
        return Err(format!(
            "request header exceeds {} bytes",
            limits.max_header_bytes
        ));
    }
    Ok(())
}

fn remote_proof_body(
    requester: &NodeId,
    header: &RemoteRequestHeader,
) -> Result<Vec<u8>, ClusterError> {
    let encoded = serde_json::to_vec(header)
        .map_err(|error| ClusterError::MalformedMessage(error.to_string()))?;
    let mut body = Vec::with_capacity(16 + requester.as_str().len() + encoded.len());
    body.extend_from_slice(b"sap-remote-v1\0");
    body.extend_from_slice(requester.as_str().as_bytes());
    body.push(0);
    body.extend_from_slice(&encoded);
    Ok(body)
}

/// Computes the shared-secret admission proof for one remote request, when configured.
#[must_use]
pub fn remote_proof(
    admission: &AdmissionPolicy,
    requester: &NodeId,
    header: &RemoteRequestHeader,
) -> Option<String> {
    let secret = admission.join_secret()?;
    let body = remote_proof_body(requester, header).ok()?;
    Some(hex_encode(&hmac_bytes(secret, &body)))
}

fn verify_remote_admission(
    admission: &AdmissionPolicy,
    requester: &NodeId,
    header: &RemoteRequestHeader,
    proof: Option<&str>,
) -> Result<(), RemoteRefusal> {
    if admission.allowed_peers().contains(requester) {
        return Ok(());
    }
    if admission.join_secret().is_none() {
        return Err(RemoteRefusal::Unauthorized {
            requester: requester.clone(),
        });
    }
    let Some(proof) = proof else {
        return Err(RemoteRefusal::Unauthorized {
            requester: requester.clone(),
        });
    };
    let body =
        remote_proof_body(requester, header).map_err(|error| RemoteRefusal::InvalidRequest {
            reason: error.to_string(),
        })?;
    match admission.admit(requester, &body, Some(proof)) {
        Ok(()) => Ok(()),
        Err(_) => Err(RemoteRefusal::InvalidProof {
            requester: requester.clone(),
        }),
    }
}

/// Cluster routing view consumed by [`RemoteClient`].
pub trait RemoteCluster: Send + Sync {
    /// Local node identifier.
    fn node_id(&self) -> NodeId;
    /// Cluster admission policy used to create remote proofs.
    fn admission(&self) -> AdmissionPolicy;
    /// Current cluster state snapshot.
    fn state(&self) -> ClusterState;
    /// Current placement plan snapshot.
    fn placement(&self) -> PlacementPlan;
    /// Records a capacity refusal for metrics; default is a no-op for test clusters.
    fn record_refusal(&self, _models: &[ModelKey]) {}
}

/// Settings for one remote client.
#[derive(Debug, Clone)]
pub struct RemoteClientConfig {
    /// Time limit for batch-style requests and connection handshakes.
    pub request_timeout: Duration,
    /// Time limit for live streaming requests.
    pub live_timeout: Duration,
    /// Maximum result bytes retained by [`RemoteExecution::collect`].
    pub max_output_bytes: u64,
}

impl Default for RemoteClientConfig {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(30),
            live_timeout: Duration::from_secs(300),
            max_output_bytes: 16 * 1024 * 1024,
        }
    }
}

impl RemoteClientConfig {
    /// Returns the timeout for one request header.
    #[must_use]
    pub fn timeout_for(&self, header: &RemoteRequestHeader) -> Duration {
        if header.step == StepKind::LiveTranscription || header.work_kind == WorkKind::Live {
            self.live_timeout
        } else {
            self.request_timeout
        }
    }
}

/// Result of opening a remote request before input is streamed.
pub enum RemoteOpen {
    /// Receiver refused before accepting input.
    Refused(RemoteRefusal),
    /// Receiver returned a cached or protocol failure before accepting input.
    Failed(RemoteFailure),
    /// Receiver accepted the request and returned a connection for streaming input.
    Accepted {
        /// Node executing the request.
        executor: NodeId,
        /// Accepted connection handle.
        connection: Box<dyn RemoteAcceptedConnection>,
    },
}

impl fmt::Debug for RemoteOpen {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(refusal) => formatter.debug_tuple("Refused").field(refusal).finish(),
            Self::Failed(failure) => formatter.debug_tuple("Failed").field(failure).finish(),
            Self::Accepted {
                executor,
                connection: _,
            } => formatter
                .debug_struct("Accepted")
                .field("executor", executor)
                .finish_non_exhaustive(),
        }
    }
}

/// Accepted connection that can stream one request's input and return its events.
#[async_trait]
pub trait RemoteAcceptedConnection: Send {
    /// Streams input and returns server events, ending with completion or failure.
    async fn run(
        self: Box<Self>,
        input: RemoteInputStream,
    ) -> Result<RemoteEventStream, ClusterError>;
}

/// Transport used by [`RemoteClient`] to open requests to other nodes.
#[async_trait]
pub trait RemoteTransport: Send + Sync {
    /// Opens one request against `target` before any input bytes are sent.
    async fn open(
        &self,
        requester: &NodeId,
        target: &NodeId,
        header: RemoteRequestHeader,
        proof: Option<String>,
    ) -> Result<RemoteOpen, ClusterError>;
}

/// Remote execution stream returned by a client.
///
/// Calling [`Self::recv`] yields chunks without retaining them so long live streams
/// stay memory-bounded; [`Self::collect`] opts into buffering the remaining output up
/// to the configured client limit.
pub struct RemoteExecution {
    /// Node executing the request.
    pub node: NodeId,
    /// Whether the request ran on the local node.
    pub local: bool,
    events: RemoteEventStream,
    max_output_bytes: u64,
}

impl RemoteExecution {
    pub(crate) fn new(
        node: NodeId,
        local: bool,
        events: RemoteEventStream,
        max_output_bytes: u64,
    ) -> Self {
        Self {
            node,
            local,
            events,
            max_output_bytes,
        }
    }

    /// Receives the next event without buffering output chunks.
    pub async fn recv(&mut self) -> Option<Result<RemoteServerEvent, RemoteFailure>> {
        self.events.recv().await
    }

    /// Drains the stream and returns buffered output plus completion metadata.
    ///
    /// # Errors
    ///
    /// Returns [`ClusterError::RemoteFailed`] on execution failure, output limit,
    /// or protocol truncation.
    pub async fn collect(mut self) -> Result<RemoteCompleted, ClusterError> {
        let mut output = Vec::new();
        loop {
            match self.recv().await {
                Some(Ok(RemoteServerEvent::Output(bytes))) => {
                    if output.len().saturating_add(bytes.len()) as u64 > self.max_output_bytes {
                        return Err(ClusterError::RemoteFailed {
                            node: self.node,
                            failure: RemoteFailure::PayloadTooLarge {
                                limit: self.max_output_bytes,
                            },
                        });
                    }
                    output.extend_from_slice(&bytes);
                }
                Some(Ok(RemoteServerEvent::Completed(completion))) => {
                    return Ok(RemoteCompleted {
                        node: self.node,
                        local: self.local,
                        output,
                        completion,
                    });
                }
                Some(Err(failure)) => {
                    return Err(ClusterError::RemoteFailed {
                        node: self.node,
                        failure,
                    });
                }
                None => {
                    return Err(ClusterError::RemoteFailed {
                        node: self.node,
                        failure: RemoteFailure::Protocol {
                            message: "event stream ended before completion".into(),
                        },
                    });
                }
            }
        }
    }
}

impl fmt::Debug for RemoteExecution {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RemoteExecution")
            .field("node", &self.node)
            .field("local", &self.local)
            .finish_non_exhaustive()
    }
}

/// Client that prefers the local copy when it has room and otherwise routes remote work.
pub struct RemoteClient {
    cluster: Arc<dyn RemoteCluster>,
    local: Option<Arc<RemoteService>>,
    transport: Option<Arc<dyn RemoteTransport>>,
    config: RemoteClientConfig,
}

impl RemoteClient {
    /// Creates a client over a cluster view, optional local service, and remote transport.
    #[must_use]
    pub fn new(
        cluster: Arc<dyn RemoteCluster>,
        local: Option<Arc<RemoteService>>,
        transport: Option<Arc<dyn RemoteTransport>>,
        config: RemoteClientConfig,
    ) -> Self {
        Self {
            cluster,
            local,
            transport,
            config,
        }
    }

    /// Returns the local node identifier.
    #[must_use]
    pub fn node_id(&self) -> NodeId {
        self.cluster.node_id()
    }

    fn local_can_host(&self, header: &RemoteRequestHeader) -> bool {
        let state = self.cluster.state();
        let local = state.local_advertisement();
        !local.draining
            && header
                .required_models
                .iter()
                .all(|model| local.loaded_models.contains(model))
    }

    /// Executes one buffered request, preferring local execution and retrying remote
    /// candidates only on pre-input refusals, open/transport errors, or open timeouts.
    ///
    /// The configured timeout is an overall deadline across local work, transport
    /// opens, retries, and final result collection.
    ///
    /// # Errors
    ///
    /// Returns routing, refusal, timeout, or execution errors from candidates.
    pub async fn execute_bytes(
        &self,
        header: RemoteRequestHeader,
        input: Bytes,
    ) -> Result<RemoteCompleted, ClusterError> {
        let timeout = self.config.timeout_for(&header);
        let deadline = tokio::time::Instant::now() + timeout;
        if let Some(local) = &self.local
            && self.local_can_host(&header)
        {
            let stream = bytes_input(input.clone());
            let attempt = tokio::time::timeout_at(deadline, async {
                match local
                    .start(self.node_id(), header.clone(), None, stream)
                    .await
                {
                    RemoteCallStart::Accepted { executor, events } => {
                        RemoteExecution::new(executor, true, events, self.config.max_output_bytes)
                            .collect()
                            .await
                    }
                    RemoteCallStart::Refused { refusal, .. } => Err(ClusterError::RemoteRefused {
                        node: self.node_id(),
                        refusal,
                    }),
                    RemoteCallStart::Failed { failure, .. } => Err(ClusterError::RemoteFailed {
                        node: self.node_id(),
                        failure,
                    }),
                }
            })
            .await;
            match attempt {
                Ok(Ok(completed)) => return Ok(completed),
                Ok(Err(ClusterError::RemoteRefused { refusal, .. })) if refusal.is_retryable() => {
                    if let RemoteRefusal::NodeFull { model, .. } = &refusal {
                        if let Some(model) = model {
                            self.cluster.record_refusal(std::slice::from_ref(model));
                        } else {
                            self.cluster.record_refusal(&header.required_models);
                        }
                    }
                }
                Ok(Err(error)) => return Err(error),
                Err(_) => {
                    return Err(ClusterError::RemoteTimeout {
                        node: self.node_id(),
                        request_id: header.request_id.clone(),
                    });
                }
            }
        }

        let candidates = self.remote_candidates(&header)?;
        if candidates.is_empty() {
            return Err(ClusterError::AllNodesFull(header.request_id));
        }
        let Some(transport) = &self.transport else {
            return Err(ClusterError::Runtime(
                "no remote transport configured".into(),
            ));
        };
        let proof = remote_proof(&self.cluster.admission(), &self.node_id(), &header);
        let total_candidates = candidates.len();
        let mut all_full = true;
        let mut last_error = None;
        for (index, candidate) in candidates.into_iter().enumerate() {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                last_error = Some(ClusterError::RemoteTimeout {
                    node: candidate,
                    request_id: header.request_id.clone(),
                });
                all_full = false;
                break;
            }
            let budget = remaining / u32::try_from(total_candidates - index).unwrap_or(1).max(1);
            let opened = tokio::time::timeout(
                budget,
                transport.open(&self.node_id(), &candidate, header.clone(), proof.clone()),
            )
            .await;
            let open = match opened {
                Err(_) => {
                    all_full = false;
                    last_error = Some(ClusterError::RemoteTimeout {
                        node: candidate,
                        request_id: header.request_id.clone(),
                    });
                    continue;
                }
                Ok(Err(error)) => {
                    all_full = false;
                    last_error = Some(error);
                    continue;
                }
                Ok(Ok(open)) => open,
            };
            match open {
                RemoteOpen::Refused(refusal) => {
                    if !refusal.is_retryable() {
                        return Err(refusal_error(&candidate, refusal));
                    }
                    if let RemoteRefusal::NodeFull { model, .. } = &refusal {
                        if let Some(model) = model {
                            self.cluster.record_refusal(std::slice::from_ref(model));
                        } else {
                            self.cluster.record_refusal(&header.required_models);
                        }
                    } else {
                        all_full = false;
                    }
                    last_error = Some(refusal_error(&candidate, refusal));
                }
                RemoteOpen::Failed(failure) => {
                    // The receiver already saw/executed this request id; retrying another
                    // candidate could duplicate work and audit entries.
                    return Err(ClusterError::RemoteFailed {
                        node: candidate,
                        failure,
                    });
                }
                RemoteOpen::Accepted {
                    executor,
                    connection,
                } => {
                    let stream = bytes_input(input.clone());
                    let attempt = tokio::time::timeout_at(deadline, async {
                        let events = connection.run(stream).await?;
                        RemoteExecution::new(executor, false, events, self.config.max_output_bytes)
                            .collect()
                            .await
                    })
                    .await;
                    return match attempt {
                        Ok(result) => result,
                        Err(_) => Err(ClusterError::RemoteTimeout {
                            node: candidate,
                            request_id: header.request_id.clone(),
                        }),
                    };
                }
            }
        }
        if all_full {
            Err(ClusterError::AllNodesFull(header.request_id))
        } else {
            Err(last_error.unwrap_or(ClusterError::AllNodesFull(header.request_id)))
        }
    }

    /// Executes one streaming request, preferring local execution and retrying remote
    /// candidates only while input has not been accepted/consumed.
    ///
    /// The configured timeout bounds the local start and remote open handshake/retries;
    /// once accepted, long live streams are governed by the receiver's idle timeout and
    /// the caller's own consumption limits.
    ///
    /// # Errors
    ///
    /// Returns routing, refusal, or connection errors; once input is consumed a failure
    /// ends the returned execution stream instead of replaying it.
    pub async fn execute_stream(
        &self,
        header: RemoteRequestHeader,
        mut input: RemoteInputStream,
    ) -> Result<RemoteExecution, ClusterError> {
        let timeout = self.config.timeout_for(&header);
        let deadline = tokio::time::Instant::now() + timeout;
        if let Some(local) = &self.local
            && self.local_can_host(&header)
        {
            let start = tokio::time::timeout_at(
                deadline,
                local.start(self.node_id(), header.clone(), None, input),
            )
            .await;
            match start {
                Err(_) => {
                    return Err(ClusterError::RemoteTimeout {
                        node: self.node_id(),
                        request_id: header.request_id.clone(),
                    });
                }
                Ok(RemoteCallStart::Accepted { executor, events }) => {
                    return Ok(RemoteExecution::new(
                        executor,
                        true,
                        events,
                        self.config.max_output_bytes,
                    ));
                }
                Ok(RemoteCallStart::Refused {
                    refusal,
                    input: returned,
                }) => {
                    input = returned;
                    if !refusal.is_retryable() {
                        return Err(refusal_error(&self.node_id(), refusal));
                    }
                    if let RemoteRefusal::NodeFull { model, .. } = &refusal {
                        if let Some(model) = model {
                            self.cluster.record_refusal(std::slice::from_ref(model));
                        } else {
                            self.cluster.record_refusal(&header.required_models);
                        }
                    }
                }
                Ok(RemoteCallStart::Failed { failure, .. }) => {
                    return Err(ClusterError::RemoteFailed {
                        node: self.node_id(),
                        failure,
                    });
                }
            }
        }

        let candidates = self.remote_candidates(&header)?;
        if candidates.is_empty() {
            return Err(ClusterError::AllNodesFull(header.request_id));
        }
        let Some(transport) = &self.transport else {
            return Err(ClusterError::Runtime(
                "no remote transport configured".into(),
            ));
        };
        let proof = remote_proof(&self.cluster.admission(), &self.node_id(), &header);
        let total_candidates = candidates.len();
        let mut all_full = true;
        let mut last_error = None;
        for (index, candidate) in candidates.into_iter().enumerate() {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                last_error = Some(ClusterError::RemoteTimeout {
                    node: candidate,
                    request_id: header.request_id.clone(),
                });
                all_full = false;
                break;
            }
            let budget = remaining / u32::try_from(total_candidates - index).unwrap_or(1).max(1);
            let opened = tokio::time::timeout(
                budget,
                transport.open(&self.node_id(), &candidate, header.clone(), proof.clone()),
            )
            .await;
            match opened {
                Err(_) => {
                    all_full = false;
                    last_error = Some(ClusterError::RemoteTimeout {
                        node: candidate,
                        request_id: header.request_id.clone(),
                    });
                }
                Ok(Err(error)) => {
                    all_full = false;
                    last_error = Some(error);
                }
                Ok(Ok(RemoteOpen::Refused(refusal))) => {
                    if !refusal.is_retryable() {
                        return Err(refusal_error(&candidate, refusal));
                    }
                    if let RemoteRefusal::NodeFull { model, .. } = &refusal {
                        if let Some(model) = model {
                            self.cluster.record_refusal(std::slice::from_ref(model));
                        } else {
                            self.cluster.record_refusal(&header.required_models);
                        }
                    } else {
                        all_full = false;
                    }
                    last_error = Some(refusal_error(&candidate, refusal));
                }
                Ok(Ok(RemoteOpen::Failed(failure))) => {
                    return Err(ClusterError::RemoteFailed {
                        node: candidate,
                        failure,
                    });
                }
                Ok(Ok(RemoteOpen::Accepted {
                    executor,
                    connection,
                })) => {
                    let events = connection.run(input).await?;
                    return Ok(RemoteExecution::new(
                        executor,
                        false,
                        events,
                        self.config.max_output_bytes,
                    ));
                }
            }
        }
        if all_full {
            Err(ClusterError::AllNodesFull(header.request_id))
        } else {
            Err(last_error.unwrap_or(ClusterError::AllNodesFull(header.request_id)))
        }
    }

    fn remote_candidates(&self, header: &RemoteRequestHeader) -> Result<Vec<NodeId>, ClusterError> {
        let state = self.cluster.state();
        let placement = self.cluster.placement();
        let local = self.node_id();
        let choice = route_work(
            &state,
            Some(&placement),
            crate::runtime::unix_ms(),
            &header.request_id,
            header.work_kind,
            &header.required_models,
        )?;
        Ok(choice
            .ordered
            .into_iter()
            .filter(|candidate| *candidate != local)
            .collect())
    }
}

fn refusal_error(node: &NodeId, refusal: RemoteRefusal) -> ClusterError {
    match refusal {
        RemoteRefusal::NodeFull { .. } => ClusterError::NodeFull(node.clone()),
        other => ClusterError::RemoteRefused {
            node: node.clone(),
            refusal: other,
        },
    }
}

fn bytes_input(input: Bytes) -> RemoteInputStream {
    Box::pin(futures_util::stream::once(async move { Ok(input) }))
}
