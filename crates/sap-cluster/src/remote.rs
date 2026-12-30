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
}

impl fmt::Display for RemoteFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PayloadTooLarge { limit } => write!(formatter, "payload exceeded {limit} bytes"),
            Self::Timeout => formatter.write_str("execution timed out"),
            Self::Audit { message } => write!(formatter, "audit failed: {message}"),
            Self::Execution { message } => write!(formatter, "execution failed: {message}"),
            Self::Protocol { message } => write!(formatter, "protocol error: {message}"),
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

/// Bounded output writer handed to a step handler.
pub struct RemoteOutput {
    tx: mpsc::Sender<Bytes>,
    remaining: u64,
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
        if len > self.remaining {
            return Err(ClusterError::RemoteLimit {
                limit: self.max_output_bytes,
            });
        }
        self.remaining -= len;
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
    /// Maximum total output bytes per request.
    pub max_output_bytes: u64,
    /// Maximum concurrently accepted requests on one node.
    pub max_in_flight: usize,
    /// Capacity of internal bounded channels.
    pub channel_capacity: usize,
    /// Execution limit for batch-style steps.
    pub request_timeout: Duration,
    /// Execution limit for live streaming steps.
    pub live_timeout: Duration,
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
            max_in_flight: 8,
            channel_capacity: 8,
            request_timeout: Duration::from_secs(30),
            live_timeout: Duration::from_secs(300),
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
}

struct DedupState {
    entries: HashMap<String, DedupEntry>,
    next_token: u64,
}

enum DedupEntry {
    InProgress {
        token_id: u64,
        result: watch::Sender<Option<CachedResult>>,
    },
    Done {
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

struct DedupToken {
    state: Arc<Mutex<DedupState>>,
    request_id: String,
    token_id: u64,
    finished: bool,
}

impl DedupToken {
    fn finish(&mut self, cached: CachedResult, limits: &RemoteLimits) {
        self.finished = true;
        let mut state = lock_mutex(&self.state);
        let sender = match state.entries.get(&self.request_id) {
            Some(DedupEntry::InProgress { token_id, result }) if *token_id == self.token_id => {
                result.clone()
            }
            _ => return,
        };
        sender.send_replace(Some(cached.clone()));
        state.entries.insert(
            self.request_id.clone(),
            DedupEntry::Done {
                cached,
                stored_at: Instant::now(),
            },
        );
        prune_dedup(&mut state, limits);
    }
}

impl Drop for DedupToken {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let mut state = lock_mutex(&self.state);
        if let Some(DedupEntry::InProgress { token_id, .. }) = state.entries.get(&self.request_id)
            && *token_id == self.token_id
        {
            state.entries.remove(&self.request_id);
        }
    }
}

enum DedupLookup {
    Cached(CachedResult),
    Wait(watch::Receiver<Option<CachedResult>>),
    Reserved(u64),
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
                next_token: 1,
            })),
            in_flight: Arc::new(Semaphore::new(max_in_flight)),
        }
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

        let timeout = self.limits.timeout_for(&header);
        let deadline = tokio::time::Instant::now() + timeout;
        let token_id = loop {
            match self.reserve_or_lookup(&header.request_id) {
                DedupLookup::Cached(cached) => return self.accept_cached(cached),
                DedupLookup::Reserved(token_id) => break token_id,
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
                        Ok(Some(cached)) => return self.accept_cached(cached),
                        Ok(None) => continue,
                        Err(_) => return RemoteAccept::Failed(RemoteFailure::Timeout),
                    }
                }
            }
        };

        let Ok(permit) = self.in_flight.clone().try_acquire_owned() else {
            self.abandon_reserved(&header.request_id, token_id);
            return RemoteAccept::Refused(RemoteRefusal::Overloaded);
        };
        let request_id = header.request_id.clone();
        let lease = match self
            .capacity
            .try_acquire(header.work_kind, &header.required_models)
        {
            Ok(lease) => lease,
            Err(refused) => {
                self.abandon_reserved(&header.request_id, token_id);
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
                request_id,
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
                tokio::spawn(async move {
                    for chunk in output {
                        if events_tx
                            .send(Ok(RemoteServerEvent::Output(chunk)))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    let _ = events_tx
                        .send(Ok(RemoteServerEvent::Completed(completion)))
                        .await;
                });
            }
            AcceptedState::Run => {
                let service = self.clone();
                let input = LimitedInput {
                    inner: input,
                    max_chunk_bytes: self.limits.max_chunk_bytes,
                    max_total_bytes: self.limits.max_input_bytes,
                    seen: 0,
                    failed: false,
                };
                let _input: RemoteInputStream = Box::pin(input);
                tokio::spawn(async move {
                    let _lease = lease;
                    let _permit = permit;
                    let mut guard = guard;
                    let timeout = service.limits.timeout_for(&header);
                    let limits = service.limits.clone();
                    let (out_tx, mut out_rx) =
                        mpsc::channel::<Bytes>(limits.channel_capacity.max(1));
                    let output = RemoteOutput {
                        tx: out_tx,
                        remaining: limits.max_output_bytes,
                        max_output_bytes: limits.max_output_bytes,
                        max_chunk_bytes: limits.max_chunk_bytes,
                    };
                    let inner = async {
                        type BoxedStepFuture =
                            Pin<Box<dyn Future<Output = Result<(), ClusterError>> + Send>>;
                        let request = header.clone();
                        let handler = service.handler.clone();
                        let mut handler: Option<BoxedStepFuture> = Some(Box::pin(async move {
                            handler.execute(request, _input, output).await
                        }));
                        let mut collected = Vec::new();
                        loop {
                            if let Some(future) = handler.as_mut() {
                                tokio::select! {
                                    completed = future.as_mut() => {
                                        handler = None;
                                        completed?;
                                    }
                                    chunk = out_rx.recv() => {
                                        if let Some(chunk) = chunk {
                                            if send_output(&events_tx, &chunk).await.is_err() {
                                                return Err(ClusterError::Runtime("remote client disconnected".into()));
                                            }
                                            collected.push(chunk);
                                        }
                                    }
                                }
                            } else {
                                match out_rx.recv().await {
                                    Some(chunk) => {
                                        if send_output(&events_tx, &chunk).await.is_err() {
                                            return Err(ClusterError::Runtime(
                                                "remote client disconnected".into(),
                                            ));
                                        }
                                        collected.push(chunk);
                                    }
                                    None => break,
                                }
                            }
                        }
                        Ok::<_, ClusterError>(collected)
                    };
                    let outcome = tokio::time::timeout(timeout, inner).await;
                    let (collected, failure) = match outcome {
                        Ok(Ok(collected)) => (collected, None),
                        Ok(Err(error)) => (Vec::new(), Some(map_handler_error(error))),
                        Err(_) => (Vec::new(), Some(RemoteFailure::Timeout)),
                    };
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
                    if let Err(message) = service.audit.record(audit_record.clone()).await {
                        audit_record.succeeded = false;
                        audit_record.error = Some(message.clone());
                        if failure.is_none() {
                            let failure = RemoteFailure::Audit { message };
                            if let Some(guard) = guard.as_mut() {
                                guard.finish(CachedResult::Failed(failure.clone()), &limits);
                            }
                            let _ = events_tx.send(Err(failure)).await;
                            return;
                        }
                    }
                    if let Some(failure) = failure {
                        if let Some(guard) = guard.as_mut() {
                            guard.finish(CachedResult::Failed(failure.clone()), &limits);
                        }
                        let _ = events_tx.send(Err(failure)).await;
                    } else {
                        let completion = RemoteCompletion {
                            executor,
                            audit: audit_record,
                        };
                        if let Some(guard) = guard.as_mut() {
                            guard.finish(
                                CachedResult::Completed {
                                    output: collected,
                                    completion: completion.clone(),
                                },
                                &limits,
                            );
                        }
                        let _ = events_tx
                            .send(Ok(RemoteServerEvent::Completed(completion)))
                            .await;
                    }
                });
            }
        }
        RemoteEventStream { rx: events_rx }
    }

    fn accept_cached(&self, cached: CachedResult) -> RemoteAccept {
        match cached {
            CachedResult::Failed(failure) => RemoteAccept::Failed(failure),
            CachedResult::Completed { output, completion } => {
                RemoteAccept::Accepted(Box::new(RemoteAccepted {
                    executor: self.node_id.clone(),
                    requester: self.node_id.clone(),
                    header: RemoteRequestHeader {
                        request_id: completion.audit.request_id.clone(),
                        work_kind: completion.audit.work_kind,
                        step: completion.audit.step,
                        required_models: completion.audit.models.clone(),
                        compliance: completion.audit.compliance,
                    },
                    state: AcceptedState::Cached { output, completion },
                    lease: None,
                    permit: None,
                    guard: None,
                }))
            }
        }
    }

    fn reserve_or_lookup(&self, request_id: &str) -> DedupLookup {
        let mut state = lock_mutex(&self.dedup);
        prune_dedup(&mut state, &self.limits);
        match state.entries.get(request_id) {
            Some(DedupEntry::Done { cached, .. }) => DedupLookup::Cached(cached.clone()),
            Some(DedupEntry::InProgress { result, .. }) => DedupLookup::Wait(result.subscribe()),
            None => {
                let token_id = state.next_token;
                state.next_token = state.next_token.saturating_add(1);
                let (tx, _rx) = watch::channel(None);
                state.entries.insert(
                    request_id.to_owned(),
                    DedupEntry::InProgress {
                        token_id,
                        result: tx,
                    },
                );
                DedupLookup::Reserved(token_id)
            }
        }
    }

    fn abandon_reserved(&self, request_id: &str, token_id: u64) {
        let mut state = lock_mutex(&self.dedup);
        if let Some(DedupEntry::InProgress {
            token_id: current, ..
        }) = state.entries.get(request_id)
            && *current == token_id
        {
            state.entries.remove(request_id);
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

fn map_handler_error(error: ClusterError) -> RemoteFailure {
    match error {
        ClusterError::RemoteLimit { limit } => RemoteFailure::PayloadTooLarge { limit },
        other => RemoteFailure::Execution {
            message: other.to_string(),
        },
    }
}

fn lock_mutex<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn prune_dedup(state: &mut DedupState, limits: &RemoteLimits) {
    let now = Instant::now();
    state.entries.retain(|_, entry| match entry {
        DedupEntry::Done { stored_at, .. } => {
            now.saturating_duration_since(*stored_at) <= limits.dedup_ttl
        }
        DedupEntry::InProgress { .. } => true,
    });
    let max_entries = limits.max_dedup_entries.max(1);
    while state.entries.len() > max_entries {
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
        state.entries.remove(&oldest);
    }
}

struct LimitedInput {
    inner: RemoteInputStream,
    max_chunk_bytes: usize,
    max_total_bytes: u64,
    seen: u64,
    failed: bool,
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

/// Remote execution stream returned by a client; tracks already-read output.
pub struct RemoteExecution {
    /// Node executing the request.
    pub node: NodeId,
    /// Whether the request ran on the local node.
    pub local: bool,
    events: RemoteEventStream,
    output: Vec<u8>,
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
            output: Vec::new(),
            max_output_bytes,
        }
    }

    /// Receives the next event while recording output for later collection.
    pub async fn recv(&mut self) -> Option<Result<RemoteServerEvent, RemoteFailure>> {
        let event = self.events.recv().await;
        if let Some(Ok(RemoteServerEvent::Output(bytes))) = &event {
            if self.output.len().saturating_add(bytes.len()) as u64 > self.max_output_bytes {
                return Some(Err(RemoteFailure::PayloadTooLarge {
                    limit: self.max_output_bytes,
                }));
            }
            self.output.extend_from_slice(bytes);
        }
        event
    }

    /// Drains the stream and returns concatenated output plus completion metadata.
    ///
    /// # Errors
    ///
    /// Returns [`ClusterError::RemoteFailed`] on execution failure or protocol truncation.
    pub async fn collect(mut self) -> Result<RemoteCompleted, ClusterError> {
        loop {
            match self.recv().await {
                Some(Ok(RemoteServerEvent::Output(_))) => {}
                Some(Ok(RemoteServerEvent::Completed(completion))) => {
                    return Ok(RemoteCompleted {
                        node: self.node,
                        local: self.local,
                        output: self.output,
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
            .field("output_bytes", &self.output.len())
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
    /// candidates on refusal or timeout with the same request ID.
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
        if let Some(local) = &self.local
            && self.local_can_host(&header)
        {
            let stream = bytes_input(input.clone());
            let attempt = tokio::time::timeout(timeout, async {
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
                Ok(Err(ClusterError::RemoteRefused { refusal, .. })) if refusal.is_retryable() => {}
                Ok(Err(ClusterError::RemoteFailed {
                    failure: RemoteFailure::Timeout,
                    ..
                })) => {}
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
        let mut all_full = true;
        let mut last_error = None;
        for candidate in candidates {
            let stream = bytes_input(input.clone());
            let attempt = tokio::time::timeout(timeout, async {
                match transport
                    .open(&self.node_id(), &candidate, header.clone(), proof.clone())
                    .await?
                {
                    RemoteOpen::Refused(refusal) => Err(refusal_error(&candidate, refusal)),
                    RemoteOpen::Failed(failure) => Err(ClusterError::RemoteFailed {
                        node: candidate.clone(),
                        failure,
                    }),
                    RemoteOpen::Accepted {
                        executor,
                        connection,
                    } => {
                        let events = connection.run(stream).await?;
                        RemoteExecution::new(executor, false, events, self.config.max_output_bytes)
                            .collect()
                            .await
                    }
                }
            })
            .await;
            match attempt {
                Ok(Ok(completed)) => return Ok(completed),
                Ok(Err(ClusterError::NodeFull(_))) => {
                    last_error = Some(ClusterError::NodeFull(candidate));
                }
                Ok(Err(ClusterError::RemoteRefused { node, refusal }))
                    if refusal.is_retryable() =>
                {
                    if !matches!(refusal, RemoteRefusal::NodeFull { .. }) {
                        all_full = false;
                    }
                    last_error = Some(ClusterError::RemoteRefused { node, refusal });
                }
                Ok(Err(ClusterError::RemoteFailed { node, failure }))
                    if matches!(failure, RemoteFailure::Timeout) =>
                {
                    all_full = false;
                    last_error = Some(ClusterError::RemoteFailed { node, failure });
                }
                Ok(Err(error)) => return Err(error),
                Err(_) => {
                    all_full = false;
                    last_error = Some(ClusterError::RemoteTimeout {
                        node: candidate,
                        request_id: header.request_id.clone(),
                    });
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
    /// candidates before their input is consumed.
    ///
    /// # Errors
    ///
    /// Returns routing, refusal, or connection errors; once input is consumed a timeout
    /// or failure ends the returned execution stream instead of replaying it.
    pub async fn execute_stream(
        &self,
        header: RemoteRequestHeader,
        mut input: RemoteInputStream,
    ) -> Result<RemoteExecution, ClusterError> {
        let timeout = self.config.timeout_for(&header);
        if let Some(local) = &self.local
            && self.local_can_host(&header)
        {
            let start = tokio::time::timeout(
                timeout,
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
                }
                Ok(RemoteCallStart::Failed {
                    failure,
                    input: returned,
                }) => {
                    input = returned;
                    if !matches!(failure, RemoteFailure::Timeout) {
                        return Err(ClusterError::RemoteFailed {
                            node: self.node_id(),
                            failure,
                        });
                    }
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
        let mut all_full = true;
        let mut last_error = None;
        for candidate in candidates {
            let opened = tokio::time::timeout(
                timeout,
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
                Ok(Err(error)) => return Err(error),
                Ok(Ok(RemoteOpen::Refused(refusal))) => {
                    if !refusal.is_retryable() {
                        return Err(refusal_error(&candidate, refusal));
                    }
                    if !matches!(refusal, RemoteRefusal::NodeFull { .. }) {
                        all_full = false;
                    }
                    last_error = Some(refusal_error(&candidate, refusal));
                }
                Ok(Ok(RemoteOpen::Failed(failure))) => {
                    if !matches!(failure, RemoteFailure::Timeout) {
                        return Err(ClusterError::RemoteFailed {
                            node: candidate,
                            failure,
                        });
                    }
                    all_full = false;
                    last_error = Some(ClusterError::RemoteFailed {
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
