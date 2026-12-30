//! Iroh endpoint and gossip runtime for cluster membership and placement.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::StreamExt;
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, EndpointAddr, SecretKey};
use iroh_gossip::{ALPN, Event, Gossip, GossipReceiver, GossipSender, TopicId};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot, watch};
use tracing::{debug, warn};

use crate::capacity::{CapacityTracker, FreeCapacity, WorkKind};
use crate::error::ClusterError;
use crate::forward::{
    ForwardLimits, ForwardRequestHeader, ForwardRuntime, ForwardService, forward_proof,
};
use crate::forward_wire::ForwardConnection;
use crate::forward_wire::{FORWARD_ALPN, ForwardProtocolHandler, open_forward};
use crate::id::{ModelKey, NodeId, PeerSeed, node_identity};
use crate::metrics::{ClusterMetrics, MetricsTracker};
use crate::placement::{PlacementPlan, RebalancePlan, compute_placement, rebalance_for_local};
use crate::remote::{
    ComplianceGate, RemoteAuditSink, RemoteClient, RemoteClientConfig, RemoteCluster, RemoteLimits,
    RemoteService, RemoteTransport, StepHandler,
};
use crate::remote_wire::{IrohRemoteTransport, REMOTE_ALPN, RemoteProtocolHandler};
use crate::routing::{RouteChoice, route_work};
use crate::session::{SessionRoute, SessionRouter};
use crate::state::{
    AdmissionPolicy, ClusterEnvelope, ClusterMessage, ClusterState, Hardware, ModelRequirements,
    NodeAdvertisement, NodeLoad, ReceiveOutcome,
};

const GOSSIP_MESSAGE_LIMIT: usize = 64 * 1024;

/// Relay-server policy for the iroh endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClusterRelayMode {
    /// Use iroh's default relay and address lookup configuration.
    #[default]
    Default,
    /// Disable relay servers (useful for private networks and local tests).
    Disabled,
}

/// Discovers initial peer public keys for joining the cluster topic.
#[async_trait]
pub trait PeerDiscovery: Send + Sync {
    /// Returns currently discoverable peers.
    async fn discover(&self) -> Result<Vec<PeerSeed>, ClusterError>;
}

/// Discovery backed by a fixed list of peers.
#[derive(Debug, Clone, Default)]
pub struct StaticDiscovery {
    peers: Vec<PeerSeed>,
}

impl StaticDiscovery {
    /// Creates static discovery from parsed peers.
    #[must_use]
    pub fn new(peers: Vec<PeerSeed>) -> Self {
        Self { peers }
    }

    /// Parses static seeds such as `node_id` or `node_id@127.0.0.1:4000`.
    pub fn from_strings(values: &[String]) -> Result<Self, ClusterError> {
        let mut peers = Vec::with_capacity(values.len());
        for value in values {
            peers.push(PeerSeed::parse_static(value)?);
        }
        Ok(Self { peers })
    }
}

#[async_trait]
impl PeerDiscovery for StaticDiscovery {
    async fn discover(&self) -> Result<Vec<PeerSeed>, ClusterError> {
        Ok(self.peers.clone())
    }
}

/// Hook used by the runtime to load and unload models assigned to this node.
#[async_trait]
pub trait ModelHost: Send + Sync {
    /// Loads one model version on this node.
    async fn load(&self, model: &ModelKey) -> Result<(), ClusterError>;
    /// Unloads one model version on this node.
    async fn unload(&self, model: &ModelKey) -> Result<(), ClusterError>;
}

/// Remote step execution wiring for a cluster node.
///
/// The handler is the integration point for #146 model backends; limits are the
/// integration point for #147 scheduling classes. The server can attach this later
/// without changing the iroh transport or remote client APIs.
#[derive(Clone)]
pub struct RemoteRuntime {
    /// Local handler that executes steps for remote callers.
    pub handler: Arc<dyn StepHandler>,
    /// Compliance gate checked for this executing node.
    pub compliance: Arc<dyn ComplianceGate>,
    /// Audit sink that records the executing node.
    pub audit: Arc<dyn RemoteAuditSink>,
    /// Optional shared capacity tracker; defaults to one built from initial free slots.
    pub capacity: Option<Arc<CapacityTracker>>,
    /// Memory, stream, concurrency, and timeout limits.
    pub limits: RemoteLimits,
}

impl RemoteRuntime {
    /// Creates remote runtime wiring with default limits and no shared capacity tracker.
    #[must_use]
    pub fn new(
        handler: Arc<dyn StepHandler>,
        compliance: Arc<dyn ComplianceGate>,
        audit: Arc<dyn RemoteAuditSink>,
    ) -> Self {
        Self {
            handler,
            compliance,
            audit,
            capacity: None,
            limits: RemoteLimits::default(),
        }
    }
}

/// Configuration for starting an iroh-backed cluster node.
pub struct ClusterOptions {
    /// Gossip topic name; nodes only exchange state with the same topic.
    pub topic: String,
    /// Who may join the cluster.
    pub admission: AdmissionPolicy,
    /// Optional hex/base32 iroh secret key; generated when omitted.
    pub node_key: Option<String>,
    /// Static seed peers (`node_id` or `node_id@addr[,addr...]`).
    pub seeds: Vec<String>,
    /// Platform discovery provider for initial or newly starting peers.
    pub discovery: Arc<dyn PeerDiscovery>,
    /// Hardware advertised to peers.
    pub hardware: Hardware,
    /// Models already loaded on this node at startup.
    pub loaded_models: BTreeSet<ModelKey>,
    /// Deployment model requirements advertised for placement.
    pub desired_models: BTreeMap<ModelKey, ModelRequirements>,
    /// Initial load advertised to peers.
    pub load: NodeLoad,
    /// Initial free work slots advertised per model and kind.
    pub free_slots: FreeCapacity,
    /// Optional availability zone advertised for replica spreading.
    pub zone: Option<String>,
    /// Peer heartbeat interval.
    pub heartbeat_interval: Duration,
    /// Interval for re-running platform discovery.
    pub discovery_interval: Duration,
    /// Time without an advertisement before a peer is considered unhealthy.
    pub peer_timeout: Duration,
    /// Relay configuration.
    pub relay_mode: ClusterRelayMode,
    /// Optional local bind address; useful for private networks and tests.
    pub bind_addr: Option<SocketAddr>,
    /// Optional local model load/unload host for automatic placement convergence.
    pub model_host: Option<Arc<dyn ModelHost>>,
    /// Timeout for one model load or unload operation before retrying later.
    pub model_operation_timeout: Duration,
    /// Optional remote step execution service hosted by this node.
    pub remote: Option<RemoteRuntime>,
    /// Optional forwarded client stream service hosted by this node.
    pub forward: Option<ForwardRuntime>,
}

impl ClusterOptions {
    /// Creates options with defaults for timings and detected hardware.
    #[must_use]
    pub fn new(
        topic: impl Into<String>,
        admission: AdmissionPolicy,
        discovery: Arc<dyn PeerDiscovery>,
    ) -> Self {
        Self {
            topic: topic.into(),
            admission,
            node_key: None,
            seeds: Vec::new(),
            discovery,
            hardware: Hardware::detect(),
            loaded_models: BTreeSet::new(),
            desired_models: BTreeMap::new(),
            load: NodeLoad::default(),
            free_slots: FreeCapacity::new(),
            zone: None,
            heartbeat_interval: Duration::from_secs(2),
            discovery_interval: Duration::from_secs(30),
            peer_timeout: Duration::from_secs(10),
            relay_mode: ClusterRelayMode::Default,
            bind_addr: None,
            model_host: None,
            model_operation_timeout: Duration::from_secs(300),
            remote: None,
            forward: None,
        }
    }
}

/// Changes to the local node advertisement.
#[derive(Debug, Clone, Default)]
pub struct LocalUpdate {
    /// Replaces the loaded model set.
    pub loaded_models: Option<BTreeSet<ModelKey>>,
    /// Replaces the advertised load.
    pub load: Option<NodeLoad>,
    /// Replaces the advertised free slots per model and kind.
    pub free_slots: Option<FreeCapacity>,
    /// Replaces the draining state.
    pub draining: Option<bool>,
    /// Replaces desired model requirements.
    pub desired_models: Option<BTreeMap<ModelKey, ModelRequirements>>,
    /// Replaces hardware information.
    pub hardware: Option<Hardware>,
}

enum RuntimeCommand {
    UpdateLocal(Box<LocalUpdate>),
    Shutdown(oneshot::Sender<()>),
}

/// Cloneable control and query handle for a running cluster node.
#[derive(Clone)]
pub struct ClusterHandle {
    node_id: NodeId,
    endpoint_addr: EndpointAddr,
    endpoint: Endpoint,
    admission: AdmissionPolicy,
    state: Arc<RwLock<ClusterState>>,
    placement: Arc<RwLock<PlacementPlan>>,
    sessions: Arc<Mutex<SessionRouter>>,
    remote_service: Option<Arc<RemoteService>>,
    forward_service: Option<Arc<ForwardService>>,
    forward_limits: ForwardLimits,
    metrics: Arc<MetricsTracker>,
    memory_lookup: MemoryLookup,
    commands: mpsc::Sender<RuntimeCommand>,
}

impl ClusterHandle {
    /// Returns this node's identifier.
    #[must_use]
    pub fn node_id(&self) -> NodeId {
        self.node_id.clone()
    }

    /// Returns this node's iroh endpoint address.
    #[must_use]
    pub fn endpoint_addr(&self) -> EndpointAddr {
        self.endpoint_addr.clone()
    }

    /// Returns the remote execution service hosted by this node, when configured.
    #[must_use]
    pub fn remote_service(&self) -> Option<Arc<RemoteService>> {
        self.remote_service.clone()
    }

    /// Returns the forwarded stream service hosted by this node, when configured.
    #[must_use]
    pub fn forward_service(&self) -> Option<Arc<ForwardService>> {
        self.forward_service.clone()
    }

    /// Opens an encrypted bounded forwarding connection to `owner`.
    ///
    /// # Errors
    ///
    /// Returns a structured refusal or transport error when the owner cannot accept it.
    pub async fn forward_to(
        &self,
        owner: &NodeId,
        header: ForwardRequestHeader,
    ) -> Result<ForwardConnection, ClusterError> {
        if owner == &self.node_id {
            return Err(ClusterError::ForwardUnavailable {
                node: owner.clone(),
                reason: "cannot forward a stream to the local node".into(),
            });
        }
        let proof = forward_proof(&self.admission, &self.node_id, &header);
        open_forward(&self.endpoint, owner, header, proof, &self.forward_limits).await
    }

    /// Returns the iroh transport used for remote step requests.
    #[must_use]
    pub fn remote_transport(&self) -> Arc<dyn RemoteTransport> {
        Arc::new(IrohRemoteTransport::new(self.endpoint.clone()))
    }

    /// Creates a remote client that prefers this node's local service and retains
    /// its own iroh transport for peer requests.
    #[must_use]
    pub fn remote_client(&self, config: RemoteClientConfig) -> RemoteClient {
        let cluster: Arc<dyn RemoteCluster> = Arc::new(self.clone());
        RemoteClient::new(
            cluster,
            self.remote_service.clone(),
            Some(self.remote_transport()),
            config,
        )
    }

    /// Returns whether this node currently remembers an address for `node_id`.
    #[must_use]
    pub fn has_peer_address(&self, node_id: &NodeId) -> bool {
        node_id
            .to_endpoint_id()
            .ok()
            .is_some_and(|endpoint_id| self.memory_lookup.get_endpoint_info(endpoint_id).is_some())
    }

    /// Returns a seed string suitable for other nodes on the same direct network.
    #[must_use]
    pub fn direct_seed(&self) -> Option<String> {
        self.endpoint_addr
            .ip_addrs()
            .next()
            .map(|addr| format!("{}@{addr}", self.node_id))
    }

    /// Returns a snapshot of the local cluster state.
    #[must_use]
    pub fn state(&self) -> ClusterState {
        read_lock(&self.state).clone()
    }

    /// Records capacity refusals for the given models.
    pub fn record_refusal(&self, models: &[ModelKey]) {
        self.metrics.record_refusal(models);
    }

    /// Returns per-model copies, free slots, refused work, and placement moves.
    #[must_use]
    pub fn metrics(&self) -> ClusterMetrics {
        let state = self.state();
        let plan = self.placement();
        self.metrics.snapshot(&state, &plan, unix_ms())
    }

    /// Returns the latest computed model placement plan.
    #[must_use]
    pub fn placement(&self) -> PlacementPlan {
        read_lock(&self.placement).clone()
    }

    /// Routes a session to a sticky healthy node and records its placement.
    pub fn route_session(
        &self,
        session_id: &str,
        required_models: &[ModelKey],
        now_ms: u64,
    ) -> Result<SessionRoute, ClusterError> {
        let state = self.state();
        let placement = self.placement();
        let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        sessions.route(
            &state,
            Some(&placement),
            now_ms,
            session_id,
            required_models,
        )
    }

    /// Routes one unit of work by free slots using two-choice selection.
    ///
    /// # Errors
    ///
    /// Returns [`ClusterError::NoHealthyNode`] when no healthy assigned host is available.
    pub fn route_work(
        &self,
        request_id: &str,
        kind: WorkKind,
        required_models: &[ModelKey],
        now_ms: u64,
    ) -> Result<RouteChoice, ClusterError> {
        let state = self.state();
        let placement = self.placement();
        route_work(
            &state,
            Some(&placement),
            now_ms,
            request_id,
            kind,
            required_models,
        )
    }

    /// Updates the local advertisement and broadcasts it to peers.
    pub async fn update_local(&self, update: LocalUpdate) -> Result<(), ClusterError> {
        self.commands
            .send(RuntimeCommand::UpdateLocal(Box::new(update)))
            .await
            .map_err(|_| ClusterError::Runtime("cluster runtime stopped".into()))
    }

    /// Broadcasts a leave message and shuts down the iroh endpoint.
    pub async fn shutdown(&self) -> Result<(), ClusterError> {
        let (reply, wait) = oneshot::channel();
        if self
            .commands
            .send(RuntimeCommand::Shutdown(reply))
            .await
            .is_err()
        {
            return Ok(());
        }
        let _ = wait.await;
        Ok(())
    }
}

/// Starts an iroh endpoint, joins the gossip topic, and spawns the cluster loop.
pub async fn start_cluster(options: ClusterOptions) -> Result<ClusterHandle, ClusterError> {
    let admission_secret = options.admission.join_secret().map(<[u8]>::to_vec);
    let (secret_key, node_id) = node_identity(options.node_key.as_deref())?;
    let topic_id = topic_id(&options.topic);
    let static_seeds = parse_static_seeds(&options.seeds)?;

    let memory_lookup = MemoryLookup::new();
    let builder = match options.relay_mode {
        ClusterRelayMode::Default => Endpoint::builder(presets::N0),
        // Minimal avoids public relay/pkarr publishing for private networks; seeds and
        // platform discovery supply explicit addresses.
        ClusterRelayMode::Disabled => Endpoint::builder(presets::Minimal),
    };
    let builder = builder
        .secret_key(secret_key.clone())
        .address_lookup(memory_lookup.clone());
    let builder = match options.bind_addr {
        Some(addr) => builder
            .bind_addr(addr)
            .map_err(|error| ClusterError::InvalidConfig(error.to_string()))?,
        None => builder,
    };
    let endpoint = builder
        .bind()
        .await
        .map_err(|error| ClusterError::Runtime(error.to_string()))?;
    let endpoint_addr = endpoint.addr();
    let remote_service = options.remote.as_ref().map(|remote| {
        let capacity = remote
            .capacity
            .clone()
            .unwrap_or_else(|| Arc::new(CapacityTracker::new(options.free_slots.clone())));
        Arc::new(RemoteService::new(
            node_id.clone(),
            options.admission.clone(),
            capacity,
            remote.handler.clone(),
            remote.compliance.clone(),
            remote.audit.clone(),
            remote.limits.clone(),
        ))
    });
    let forward_limits = options
        .forward
        .as_ref()
        .map(|forward| forward.limits.clone())
        .unwrap_or_default();
    let forward_service = options.forward.as_ref().map(|forward| {
        Arc::new(ForwardService::new(
            node_id.clone(),
            options.admission.clone(),
            forward.handler.clone(),
            forward.limits.clone(),
        ))
    });
    let gossip = Gossip::builder()
        .max_message_size(GOSSIP_MESSAGE_LIMIT)
        .spawn(endpoint.clone());
    let mut router_builder = Router::builder(endpoint.clone()).accept(ALPN, gossip.clone());
    if let Some(service) = remote_service.clone() {
        router_builder = router_builder.accept(REMOTE_ALPN, RemoteProtocolHandler::new(service));
    }
    if let Some(service) = forward_service.clone() {
        router_builder = router_builder.accept(FORWARD_ALPN, ForwardProtocolHandler::new(service));
    }
    let router = router_builder.spawn();

    let metrics = Arc::new(MetricsTracker::default());
    let hub = ClusterHub {
        node_id: node_id.clone(),
        secret_key,
        incarnation: next_incarnation(),
        admission_secret,
        memory_lookup,
        state: Arc::new(RwLock::new(ClusterState::new(
            NodeAdvertisement {
                id: node_id.clone(),
                hardware: options.hardware.clone(),
                loaded_models: options.loaded_models.clone(),
                load: options.load,
                desired_models: options.desired_models.clone(),
                draining: false,
                free_slots: options.free_slots.clone(),
                zone: options.zone.clone(),
            },
            options.admission.clone(),
            duration_ms(options.peer_timeout),
        )?)),
        placement: Arc::new(RwLock::new(PlacementPlan::default())),
        metrics: metrics.clone(),
    };

    let mut bootstrap = BTreeSet::new();
    apply_peers(&hub, &static_seeds, &mut bootstrap, &mut BTreeSet::new())?;
    let mut initial_discovered = BTreeSet::new();
    match options.discovery.discover().await {
        Ok(peers) => {
            for peer in &peers {
                if peer.node_id != node_id
                    && let Ok(endpoint_id) = peer.node_id.to_endpoint_id()
                {
                    initial_discovered.insert(endpoint_id);
                }
            }
            let mut joined = BTreeSet::new();
            apply_peers(&hub, &peers, &mut bootstrap, &mut joined)?;
        }
        Err(error) => warn!(%error, "initial cluster peer discovery failed"),
    }

    let topic = gossip
        .subscribe(topic_id, bootstrap.iter().copied().collect())
        .await
        .map_err(|error| ClusterError::Runtime(error.to_string()))?;
    let (sender, receiver) = topic.split();

    {
        let now = unix_ms();
        let state = read_lock(&hub.state);
        let plan = compute_placement(&state, now, &state.desired_models(now));
        *write_lock(&hub.placement) = plan;
    }

    let (commands_tx, commands_rx) = mpsc::channel(16);
    let handle = ClusterHandle {
        node_id,
        endpoint_addr,
        endpoint: endpoint.clone(),
        admission: options.admission.clone(),
        state: hub.state.clone(),
        placement: hub.placement.clone(),
        sessions: Arc::new(Mutex::new(SessionRouter::with_metrics(metrics.clone()))),
        remote_service,
        forward_service,
        forward_limits,
        metrics,
        memory_lookup: hub.memory_lookup.clone(),
        commands: commands_tx,
    };
    tokio::spawn(run_cluster(
        hub,
        HubTransport {
            sender,
            receiver,
            router,
            endpoint,
            initial_discovered,
        },
        options,
        commands_rx,
    ));
    Ok(handle)
}

struct HubTransport {
    sender: GossipSender,
    receiver: GossipReceiver,
    router: Router,
    endpoint: Endpoint,
    initial_discovered: BTreeSet<iroh::EndpointId>,
}

struct ClusterHub {
    node_id: NodeId,
    secret_key: SecretKey,
    incarnation: u64,
    admission_secret: Option<Vec<u8>>,
    memory_lookup: MemoryLookup,
    state: Arc<RwLock<ClusterState>>,
    placement: Arc<RwLock<PlacementPlan>>,
    metrics: Arc<MetricsTracker>,
}

fn parse_static_seeds(values: &[String]) -> Result<Vec<PeerSeed>, ClusterError> {
    values
        .iter()
        .map(|value| PeerSeed::parse_static(value))
        .collect()
}

fn apply_peers(
    hub: &ClusterHub,
    peers: &[PeerSeed],
    bootstrap: &mut BTreeSet<iroh::EndpointId>,
    newly_discovered: &mut BTreeSet<iroh::EndpointId>,
) -> Result<(), ClusterError> {
    for peer in peers {
        if peer.node_id == hub.node_id {
            continue;
        }
        let endpoint_id = peer.node_id.to_endpoint_id()?;
        if let Some(addr) = &peer.endpoint_addr {
            hub.memory_lookup.add_endpoint_info(addr.clone());
        }
        bootstrap.insert(endpoint_id);
        newly_discovered.insert(endpoint_id);
    }
    Ok(())
}

fn remove_peer(
    peer: &NodeId,
    memory_lookup: &MemoryLookup,
    joined: &mut BTreeSet<iroh::EndpointId>,
) {
    if let Ok(endpoint_id) = peer.to_endpoint_id() {
        memory_lookup.remove_endpoint_info(endpoint_id);
        joined.remove(&endpoint_id);
    }
}

async fn run_cluster(
    hub: ClusterHub,
    mut transport: HubTransport,
    options: ClusterOptions,
    mut commands: mpsc::Receiver<RuntimeCommand>,
) {
    let mut heartbeat =
        tokio::time::interval(options.heartbeat_interval.max(Duration::from_millis(10)));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut discovery =
        tokio::time::interval(options.discovery_interval.max(Duration::from_millis(50)));
    discovery.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut joined_peers: BTreeSet<iroh::EndpointId> = transport.initial_discovered.clone();
    let mut discovered_peers: BTreeSet<iroh::EndpointId> = transport.initial_discovered.clone();
    let (desired_tx, desired_rx) = watch::channel(BTreeSet::new());
    let (done_tx, mut done_rx) = mpsc::channel(4);
    let reconciler = options.model_host.clone().map(|host| {
        tokio::spawn(run_reconciler(
            hub.state.clone(),
            hub.placement.clone(),
            host,
            desired_rx,
            done_tx,
            options.model_operation_timeout,
        ))
    });

    if refresh_placement(&hub) {
        debug!("initial cluster placement computed");
    }
    submit_desired(&hub, &desired_tx);
    if let Err(error) = broadcast_local(&hub, &transport.sender).await {
        warn!(%error, "initial cluster advertisement failed");
    }

    loop {
        tokio::select! {
            event = transport.receiver.next() => {
                match event {
                    Some(Ok(Event::Received(message))) => {
                        match ClusterEnvelope::from_bytes(&message.content) {
                            Ok(envelope) => match apply_envelope(&hub, envelope) {
                                Ok(outcome) => {
                                    if let ReceiveOutcome::Left(ref peer) = outcome {
                                        remove_peer(peer, &hub.memory_lookup, &mut joined_peers);
                                        discovered_peers.retain(|id| {
                                            NodeId::from_endpoint_id(*id) != *peer
                                        });
                                    }
                                    let changed = refresh_placement(&hub);
                                    submit_desired(&hub, &desired_tx);
                                    if (changed
                                        || matches!(
                                            outcome,
                                            ReceiveOutcome::Joined(_) | ReceiveOutcome::Left(_)
                                        ))
                                        && let Err(error) =
                                            broadcast_local(&hub, &transport.sender).await
                                    {
                                        warn!(%error, "cluster advertisement failed");
                                    }
                                }
                                Err(error) => {
                                    warn!(%error, from = %message.delivered_from.fmt_short(), "rejected cluster message");
                                }
                            },
                            Err(error) => {
                                warn!(%error, "ignoring malformed cluster gossip payload");
                            }
                        }
                    }
                    Some(Ok(Event::NeighborUp(peer))) => {
                        debug!(peer = %peer.fmt_short(), "cluster neighbor up");
                        if let Some(info) = transport.endpoint.remote_info(peer).await {
                            let addr = EndpointAddr::from_parts(
                                info.id(),
                                info.into_addrs().map(|addr| addr.into_addr()),
                            );
                            hub.memory_lookup.add_endpoint_info(addr);
                        }
                        if let Err(error) = broadcast_local(&hub, &transport.sender).await {
                            warn!(%error, "cluster advertisement failed");
                        }
                    }
                    Some(Ok(Event::NeighborDown(peer))) => {
                        debug!(peer = %peer.fmt_short(), "cluster neighbor down");
                    }
                    Some(Ok(Event::Lagged)) => {
                        warn!("cluster gossip receiver lagged; continuing from fresh state");
                    }
                    Some(Err(error)) => {
                        warn!(%error, "cluster gossip receive failed");
                    }
                    Some(Ok(_)) => {}
                    None => break,
                }
            }
            _ = heartbeat.tick() => {
                let now = unix_ms();
                let expired = write_lock(&hub.state).prune_expired(now);
                if !expired.is_empty() {
                    for peer in &expired {
                        remove_peer(peer, &hub.memory_lookup, &mut joined_peers);
                        discovered_peers.retain(|id| NodeId::from_endpoint_id(*id) != *peer);
                    }
                    debug!(peers = ?expired, "cluster peers expired");
                }
                refresh_placement(&hub);
                submit_desired(&hub, &desired_tx);
                if let Err(error) = broadcast_local(&hub, &transport.sender).await {
                    warn!(%error, "cluster heartbeat advertisement failed");
                }
            }
            _ = discovery.tick() => {
                match options.discovery.discover().await {
                    Ok(peers) => {
                        let mut current = BTreeSet::new();
                        for peer in &peers {
                            if peer.node_id != hub.node_id
                                && let Ok(id) = peer.node_id.to_endpoint_id()
                            {
                                current.insert(id);
                            }
                        }
                        let stale: Vec<_> = discovered_peers
                            .difference(&current)
                            .copied()
                            .collect();
                        let now = unix_ms();
                        for id in stale {
                            let node = NodeId::from_endpoint_id(id);
                            let healthy = read_lock(&hub.state).is_healthy(&node, now);
                            if !healthy {
                                hub.memory_lookup.remove_endpoint_info(id);
                                joined_peers.remove(&id);
                                discovered_peers.remove(&id);
                            }
                        }
                        discovered_peers.extend(current);
                        let mut bootstrap = BTreeSet::new();
                        let mut newly_discovered = BTreeSet::new();
                        if let Err(error) = apply_peers(&hub, &peers, &mut bootstrap, &mut newly_discovered) {
                            warn!(%error, "cluster peer discovery failed");
                        } else {
                            newly_discovered.retain(|peer| joined_peers.insert(*peer));
                            if !newly_discovered.is_empty() {
                                let new_ids: Vec<_> = newly_discovered.into_iter().collect();
                                if let Err(error) = transport.sender.join_peers(new_ids).await {
                                    warn!(%error, "cluster join of discovered peers failed");
                                }
                            }
                        }
                    }
                    Err(error) => warn!(%error, "cluster peer discovery failed"),
                }
            }
            Some(()) = done_rx.recv() => {
                refresh_placement(&hub);
                submit_desired(&hub, &desired_tx);
                if let Err(error) = broadcast_local(&hub, &transport.sender).await {
                    warn!(%error, "cluster model advertisement failed");
                }
            }
            command = commands.recv() => {
                match command {
                    Some(RuntimeCommand::UpdateLocal(update)) => {
                        {
                            let mut state = write_lock(&hub.state);
                            state.update_local(|advertisement| {
                                if let Some(models) = &update.loaded_models {
                                    advertisement.loaded_models = models.clone();
                                }
                                if let Some(load) = update.load {
                                    advertisement.load = load;
                                }
                                if let Some(free_slots) = &update.free_slots {
                                    advertisement.free_slots = free_slots.clone();
                                }
                                if let Some(draining) = update.draining {
                                    advertisement.draining = draining;
                                }
                                if let Some(models) = &update.desired_models {
                                    advertisement.desired_models = models.clone();
                                }
                                if let Some(hardware) = &update.hardware {
                                    advertisement.hardware = hardware.clone();
                                }
                            });
                        }
                        refresh_placement(&hub);
                        submit_desired(&hub, &desired_tx);
                        if let Err(error) = broadcast_local(&hub, &transport.sender).await {
                            warn!(%error, "cluster advertisement failed");
                        }
                    }
                    Some(RuntimeCommand::Shutdown(reply)) => {
                        if let Some(task) = &reconciler {
                            task.abort();
                        }
                        let generation = {
                            let state = read_lock(&hub.state);
                            state.local_generation().saturating_add(1)
                        };
                        if let Ok(envelope) = ClusterEnvelope::seal(
                            &hub.secret_key,
                            hub.incarnation,
                            generation,
                            ClusterMessage::Leave {
                                reason: Some("shutdown".into()),
                            },
                            hub.admission_secret.as_deref(),
                        ) && let Ok(bytes) = envelope.to_bytes()
                        {
                            let _ = transport.sender.broadcast(Bytes::from(bytes)).await;
                            // Give the gossip actor a moment to flush the leave before stopping it.
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                        let _ = transport.router.shutdown().await;
                        transport.endpoint.close().await;
                        let _ = reply.send(());
                        break;
                    }
                    None => break,
                }
            }
        }
    }
    if let Some(task) = reconciler {
        task.abort();
    }
    let _ = transport.router.shutdown().await;
}

fn submit_desired(hub: &ClusterHub, desired_tx: &watch::Sender<BTreeSet<ModelKey>>) {
    let local = read_lock(&hub.state).local_advertisement().clone();
    // A draining node keeps its models loaded until its work has moved.
    let desired = if local.draining {
        local.loaded_models
    } else {
        read_lock(&hub.placement).desired_for(&hub.node_id)
    };
    // Always notify so deferred load-before-unload actions wake when peer state changes.
    desired_tx.send_replace(desired);
}

async fn run_reconciler(
    state: Arc<RwLock<ClusterState>>,
    placement: Arc<RwLock<PlacementPlan>>,
    host: Arc<dyn ModelHost>,
    mut desired_rx: watch::Receiver<BTreeSet<ModelKey>>,
    done_tx: mpsc::Sender<()>,
    operation_timeout: Duration,
) {
    let mut desired = desired_rx.borrow_and_update().clone();
    loop {
        let mut failed = false;
        {
            let (state_snapshot, plan_snapshot) = {
                let state = read_lock(&state);
                let placement = read_lock(&placement);
                (state.clone(), placement.clone())
            };
            if !state_snapshot.local_advertisement().draining {
                let rebalance = rebalance_for_local(&state_snapshot, &plan_snapshot, unix_ms());
                // Safe unloads first: can_unload already holds replacements back until the
                // new pipeline is complete, so old/new versions that cannot coexist can swap.
                let next = if let Some(model) = rebalance.unload.first() {
                    Some((model.clone(), false))
                } else {
                    rebalance.load.first().cloned().map(|model| (model, true))
                };
                if let Some((model, is_load)) = next {
                    let operation = async {
                        if is_load {
                            host.load(&model).await
                        } else {
                            host.unload(&model).await
                        }
                    };
                    match tokio::time::timeout(operation_timeout, operation).await {
                        Ok(Ok(())) => {
                            {
                                let mut state = write_lock(&state);
                                state.update_local(|advertisement| {
                                    if is_load {
                                        advertisement.loaded_models.insert(model.clone());
                                    } else {
                                        advertisement.loaded_models.remove(&model);
                                    }
                                });
                            }
                            let _ = done_tx.try_send(());
                        }
                        Ok(Err(error)) => {
                            warn!(
                                %error,
                                model = %model,
                                action = if is_load { "load" } else { "unload" },
                                "cluster model operation failed"
                            );
                            failed = true;
                        }
                        Err(_) => {
                            warn!(
                                model = %model,
                                action = if is_load { "load" } else { "unload" },
                                timeout_ms = duration_ms(operation_timeout),
                                "cluster model operation timed out"
                            );
                            failed = true;
                        }
                    }
                }
            }
            let _ = desired;
        }
        if failed {
            tokio::select! {
                changed = desired_rx.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    desired = desired_rx.borrow_and_update().clone();
                }
                () = tokio::time::sleep(Duration::from_secs(5)) => {
                    desired = desired_rx.borrow_and_update().clone();
                }
            }
        } else if desired_rx.changed().await.is_err() {
            break;
        } else {
            desired = desired_rx.borrow_and_update().clone();
        }
    }
}

fn apply_envelope(
    hub: &ClusterHub,
    envelope: ClusterEnvelope,
) -> Result<ReceiveOutcome, ClusterError> {
    let mut state = write_lock(&hub.state);
    state.receive(envelope, unix_ms())
}

async fn broadcast_local(hub: &ClusterHub, sender: &GossipSender) -> Result<(), ClusterError> {
    let (generation, advertisement) = {
        let mut state = write_lock(&hub.state);
        let generation = state.update_local(|_| {});
        (generation, state.local_advertisement().clone())
    };
    let envelope = ClusterEnvelope::seal(
        &hub.secret_key,
        hub.incarnation,
        generation,
        ClusterMessage::Advertisement(advertisement),
        hub.admission_secret.as_deref(),
    )?;
    sender
        .broadcast(Bytes::from(envelope.to_bytes()?))
        .await
        .map_err(|error| ClusterError::Runtime(error.to_string()))
}

fn refresh_placement(hub: &ClusterHub) -> bool {
    let now = unix_ms();
    let (view, requests) = {
        let state = read_lock(&hub.state);
        (state.clone(), state.desired_models(now))
    };
    let old = read_lock(&hub.placement).clone();
    let plan = compute_placement(&view, now, &requests);
    let changed = {
        let mut placement = write_lock(&hub.placement);
        let changed = *placement != plan;
        *placement = plan.clone();
        changed
    };
    if changed {
        hub.metrics.record_placement_change(&old, &plan);
        debug!(?plan, "cluster model placement updated");
    }
    changed
}

impl RemoteCluster for ClusterHandle {
    fn node_id(&self) -> NodeId {
        self.node_id.clone()
    }

    fn admission(&self) -> AdmissionPolicy {
        self.admission.clone()
    }

    fn state(&self) -> ClusterState {
        self.state()
    }

    fn placement(&self) -> PlacementPlan {
        self.placement()
    }

    fn record_refusal(&self, models: &[ModelKey]) {
        ClusterHandle::record_refusal(self, models);
    }
}

/// Computes local load/unload actions for a snapshot without applying them.
#[must_use]
pub fn local_rebalance_actions(
    state: &ClusterState,
    plan: &PlacementPlan,
    now_ms: u64,
) -> RebalancePlan {
    rebalance_for_local(state, plan, now_ms)
}

/// Current wall-clock time in milliseconds since the Unix epoch.
#[must_use]
pub fn unix_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn topic_id(topic: &str) -> TopicId {
    let mut hasher = Sha256::new();
    hasher.update(b"sap-cluster-topic-v1\0");
    hasher.update(topic.as_bytes());
    let digest: [u8; 32] = hasher.finalize().into();
    TopicId::from_bytes(digest)
}

fn next_incarnation() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let mixed = u64::try_from(nanos).unwrap_or(0);
    mixed ^ (u64::from(std::process::id()) << 32) ^ counter
}

fn read_lock<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

fn write_lock<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}
