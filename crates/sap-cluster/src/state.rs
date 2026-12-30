//! Gossip-carried cluster state: advertisements, membership, and admission.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use hmac::{Hmac, KeyInit, Mac};
use iroh::{SecretKey, Signature};
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::Sha256;

use crate::capacity::FreeCapacity;
use crate::error::ClusterError;
use crate::id::{ModelKey, NodeId};

type HmacSha256 = Hmac<Sha256>;

/// One accelerator visible to a node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuDevice {
    /// Device name or label.
    pub name: String,
    /// Usable accelerator memory in MiB.
    pub memory_mb: u64,
}

/// Hardware advertised by a node for placement decisions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Hardware {
    /// Logical CPU cores available to this process.
    pub cpu_cores: u32,
    /// Total host memory in MiB.
    pub memory_mb: u64,
    /// Accelerators visible to this node.
    #[serde(default)]
    pub gpus: Vec<GpuDevice>,
}

impl Hardware {
    /// Detects CPU, host memory, and optional accelerator memory.
    ///
    /// `SAP_CLUSTER_GPU_MEMORY_MB` (a comma-separated list of MiB values such as
    /// `24576,24576`) overrides detection. Otherwise NVIDIA GPUs are queried via
    /// `nvidia-smi` when present and DRM VRAM sysfs entries are read as a fallback.
    #[must_use]
    pub fn detect() -> Self {
        let cpu_cores = std::thread::available_parallelism()
            .map(|value| u32::try_from(value.get()).unwrap_or(u32::MAX))
            .unwrap_or(1);
        let memory_mb = detect_memory_mb();
        let gpus = match std::env::var("SAP_CLUSTER_GPU_MEMORY_MB") {
            Ok(value) => parse_gpus(&value),
            Err(_) => detect_gpus(),
        };
        Self {
            cpu_cores,
            memory_mb,
            gpus,
        }
    }

    /// Returns the largest single accelerator memory in MiB.
    #[must_use]
    pub fn max_gpu_memory_mb(&self) -> u64 {
        self.gpus
            .iter()
            .map(|device| device.memory_mb)
            .max()
            .unwrap_or(0)
    }
}

fn detect_memory_mb() -> u64 {
    let Ok(contents) = std::fs::read_to_string(Path::new("/proc/meminfo")) else {
        return 0;
    };
    contents
        .lines()
        .find_map(|line| {
            let rest = line.strip_prefix("MemTotal:")?;
            let kib = rest.split_whitespace().next()?.parse::<u64>().ok()?;
            Some(kib / 1024)
        })
        .unwrap_or(0)
}

fn parse_gpus(value: &str) -> Vec<GpuDevice> {
    value
        .split(',')
        .enumerate()
        .filter_map(|(index, raw)| {
            let memory_mb = raw.trim().parse::<u64>().ok().filter(|value| *value > 0)?;
            Some(GpuDevice {
                name: format!("gpu-{index}"),
                memory_mb,
            })
        })
        .collect()
}

fn detect_gpus() -> Vec<GpuDevice> {
    if let Ok(output) = std::process::Command::new("nvidia-smi")
        .args([
            "--query-gpu=name,memory.total",
            "--format=csv,noheader,nounits",
        ])
        .output()
        && output.status.success()
    {
        let gpus: Vec<GpuDevice> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let (name, memory) = line.rsplit_once(',')?;
                let memory_mb = memory
                    .trim()
                    .parse::<u64>()
                    .ok()
                    .filter(|value| *value > 0)?;
                Some(GpuDevice {
                    name: name.trim().to_owned(),
                    memory_mb,
                })
            })
            .collect();
        if !gpus.is_empty() {
            return gpus;
        }
    }
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return Vec::new();
    };
    let mut gpus = Vec::new();
    let mut cards: Vec<_> = entries
        .filter_map(Result::ok)
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("card") && !name.contains('-')
        })
        .collect();
    cards.sort_by_key(|entry| entry.file_name());
    for entry in cards {
        let path = entry.path().join("device/mem_info_vram_total");
        let Ok(bytes) = std::fs::read_to_string(path) else {
            continue;
        };
        let Ok(bytes) = bytes.trim().parse::<u64>() else {
            continue;
        };
        let memory_mb = bytes / (1024 * 1024);
        if memory_mb > 0 {
            gpus.push(GpuDevice {
                name: entry.file_name().to_string_lossy().into_owned(),
                memory_mb,
            });
        }
    }
    gpus
}

/// Maximum number of replicas a model may run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplicaCount {
    /// A fixed maximum number of copies.
    Fixed(u32),
    /// One copy on every capable healthy node; intended for live models.
    AllCapable,
}

impl Default for ReplicaCount {
    fn default() -> Self {
        Self::Fixed(1)
    }
}

impl ReplicaCount {
    /// Returns the maximum number of copies out of `eligible` capable nodes.
    #[must_use]
    pub const fn limit(self, eligible: usize) -> usize {
        match self {
            Self::Fixed(count) => {
                if count as usize > eligible {
                    eligible
                } else {
                    count as usize
                }
            }
            Self::AllCapable => eligible,
        }
    }

    /// Combines two replica maximums by taking the larger one.
    #[must_use]
    pub const fn max(self, other: Self) -> Self {
        match (self, other) {
            (Self::AllCapable, _) | (_, Self::AllCapable) => Self::AllCapable,
            (Self::Fixed(left), Self::Fixed(right)) => {
                Self::Fixed(if left > right { left } else { right })
            }
        }
    }
}

impl Serialize for ReplicaCount {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Fixed(count) => serializer.serialize_u32(*count),
            Self::AllCapable => serializer.serialize_str("all"),
        }
    }
}

impl<'de> Deserialize<'de> for ReplicaCount {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ReplicaCountVisitor;

        impl Visitor<'_> for ReplicaCountVisitor {
            type Value = ReplicaCount;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a copy count or \"all\" for every capable node")
            }

            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
                let count =
                    u32::try_from(value).map_err(|_| E::custom("replica count exceeds u32"))?;
                Ok(ReplicaCount::Fixed(count))
            }

            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
                let count = u32::try_from(value)
                    .map_err(|_| E::custom("replica count must be a non-negative u32"))?;
                Ok(ReplicaCount::Fixed(count))
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                match value {
                    "all" | "all_capable" | "every_capable" | "every_capable_node"
                    | "all_nodes" => Ok(ReplicaCount::AllCapable),
                    other => Err(E::custom(format!(
                        "unknown replica count '{other}'; expected a number or \"all\""
                    ))),
                }
            }
        }

        deserializer.deserialize_any(ReplicaCountVisitor)
    }
}

const fn default_min_copies() -> u32 {
    1
}

/// Minimum and maximum copy counts for one model version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelPolicy {
    /// Fewest copies placement should keep.
    #[serde(default = "default_min_copies")]
    pub min_copies: u32,
    /// Most copies placement may keep.
    #[serde(default)]
    pub max_copies: ReplicaCount,
}

impl Default for ModelPolicy {
    fn default() -> Self {
        Self {
            min_copies: 1,
            max_copies: ReplicaCount::Fixed(1),
        }
    }
}

impl ModelPolicy {
    /// Creates a policy with fixed minimum and maximum copy counts.
    #[must_use]
    pub const fn fixed(copies: u32) -> Self {
        Self {
            min_copies: copies,
            max_copies: ReplicaCount::Fixed(copies),
        }
    }

    /// Creates a policy with an explicit minimum and maximum.
    #[must_use]
    pub const fn new(min_copies: u32, max_copies: ReplicaCount) -> Self {
        Self {
            min_copies,
            max_copies,
        }
    }

    /// Creates a policy that places one copy on every capable healthy node.
    #[must_use]
    pub const fn all_capable() -> Self {
        Self {
            min_copies: 1,
            max_copies: ReplicaCount::AllCapable,
        }
    }

    /// Combines policies advertised by different nodes, keeping the strongest guarantees.
    #[must_use]
    pub fn merge(self, other: Self) -> Self {
        Self {
            min_copies: self.min_copies.max(other.min_copies),
            max_copies: self.max_copies.max(other.max_copies),
        }
    }
}

/// Resource requirements for placing one model version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ModelRequirements {
    /// Minimum host memory in MiB.
    pub memory_mb: u64,
    /// Minimum accelerator memory in MiB; zero means CPU-capable.
    pub gpu_memory_mb: u64,
    /// Replica copy bounds for this model.
    #[serde(default)]
    pub policy: ModelPolicy,
}

impl ModelRequirements {
    /// Returns whether `hardware` can host a model with these requirements.
    #[must_use]
    pub fn fits(&self, hardware: &Hardware) -> bool {
        hardware.memory_mb >= self.memory_mb
            && (self.gpu_memory_mb == 0 || hardware.max_gpu_memory_mb() >= self.gpu_memory_mb)
    }

    /// Merges requirements advertised by another node, keeping the stricter values.
    pub fn merge(&mut self, incoming: &Self) {
        self.memory_mb = self.memory_mb.max(incoming.memory_mb);
        self.gpu_memory_mb = self.gpu_memory_mb.max(incoming.gpu_memory_mb);
        self.policy = self.policy.merge(incoming.policy);
    }
}

/// Current request load reported by a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct NodeLoad {
    /// Requests currently executing.
    pub active_requests: u32,
    /// Requests waiting for capacity.
    pub queued_requests: u32,
}

impl NodeLoad {
    /// Total in-flight and queued requests.
    #[must_use]
    pub const fn total(self) -> u32 {
        self.active_requests.saturating_add(self.queued_requests)
    }
}

/// Gossip payload advertised by each node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeAdvertisement {
    /// Advertising node.
    pub id: NodeId,
    /// Hardware available on the node.
    pub hardware: Hardware,
    /// Model versions currently loaded on the node.
    #[serde(default)]
    pub loaded_models: BTreeSet<ModelKey>,
    /// Current request load.
    #[serde(default)]
    pub load: NodeLoad,
    /// Models required by the cluster deployment with their placement requirements.
    #[serde(default)]
    pub desired_models: BTreeMap<ModelKey, ModelRequirements>,
    /// Whether the node is draining and should not receive new placements or sessions.
    #[serde(default)]
    pub draining: bool,
    /// Free work slots per model and kind of work.
    #[serde(default)]
    pub free_slots: FreeCapacity,
    /// Availability zone used to spread replicas when known.
    #[serde(default)]
    pub zone: Option<String>,
}

/// Gossip messages exchanged by cluster nodes.
///
/// This deliberately carries placement/load only. Durable jobs, sessions, and audio
/// state stay in Postgres and object storage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClusterMessage {
    /// Node heartbeat, join, or state update.
    Advertisement(NodeAdvertisement),
    /// Node is leaving the cluster.
    Leave {
        /// Optional human-readable reason.
        #[serde(default)]
        reason: Option<String>,
    },
}

/// Signed gossip envelope with optional shared-secret admission proof.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClusterEnvelope {
    /// Claimed sender node.
    pub sender: NodeId,
    /// Random per-process incarnation so restarted nodes can rejoin immediately.
    pub incarnation: u64,
    /// Monotonic per-incarnation message generation.
    pub generation: u64,
    /// Signed payload.
    pub message: ClusterMessage,
    /// Optional keyed admission proof for shared-secret joins.
    #[serde(default)]
    pub hmac: Option<String>,
    /// Ed25519 signature by the sender's iroh endpoint key.
    pub signature: Signature,
    /// Wire schema version; absent or 0 is the step-1 signed-body schema.
    #[serde(default, skip_serializing_if = "is_zero_schema")]
    pub schema: u32,
    /// Schema-2 signature covering the full advertisement including new fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_v2: Option<Signature>,
}

const fn is_zero_schema(schema: &u32) -> bool {
    *schema == 0
}

const CURRENT_SCHEMA: u32 = 2;

/// Legacy step-1 projections used to verify and produce signatures old peers can check.
#[derive(Serialize)]
struct LegacyHmacBody<'a> {
    sender: &'a NodeId,
    incarnation: u64,
    generation: u64,
    message: &'a LegacyClusterMessage,
}

#[derive(Serialize)]
struct LegacySignedBody<'a> {
    sender: &'a NodeId,
    incarnation: u64,
    generation: u64,
    message: &'a LegacyClusterMessage,
    hmac: &'a Option<String>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum LegacyClusterMessage {
    Advertisement(LegacyNodeAdvertisement),
    Leave {
        #[serde(default)]
        reason: Option<String>,
    },
}

#[derive(Serialize)]
struct LegacyNodeAdvertisement {
    id: NodeId,
    hardware: Hardware,
    loaded_models: BTreeSet<ModelKey>,
    load: NodeLoad,
    desired_models: BTreeMap<ModelKey, LegacyModelRequirements>,
    draining: bool,
}

#[derive(Serialize)]
struct LegacyModelRequirements {
    memory_mb: u64,
    gpu_memory_mb: u64,
}

#[derive(Serialize)]
struct SignedBodyV2<'a> {
    schema: u32,
    sender: &'a NodeId,
    incarnation: u64,
    generation: u64,
    message: &'a ClusterMessage,
    hmac: &'a Option<String>,
}

impl LegacyClusterMessage {
    fn from_message(message: &ClusterMessage) -> Self {
        match message {
            ClusterMessage::Advertisement(advertisement) => {
                Self::Advertisement(LegacyNodeAdvertisement {
                    id: advertisement.id.clone(),
                    hardware: advertisement.hardware.clone(),
                    loaded_models: advertisement.loaded_models.clone(),
                    load: advertisement.load,
                    desired_models: advertisement
                        .desired_models
                        .iter()
                        .map(|(model, requirements)| {
                            (
                                model.clone(),
                                LegacyModelRequirements {
                                    memory_mb: requirements.memory_mb,
                                    gpu_memory_mb: requirements.gpu_memory_mb,
                                },
                            )
                        })
                        .collect(),
                    draining: advertisement.draining,
                })
            }
            ClusterMessage::Leave { reason } => Self::Leave {
                reason: reason.clone(),
            },
        }
    }
}

fn message_is_legacy(message: &ClusterMessage) -> bool {
    match message {
        ClusterMessage::Advertisement(advertisement) => {
            advertisement.free_slots.is_empty()
                && advertisement.zone.is_none()
                && advertisement
                    .desired_models
                    .values()
                    .all(|requirements| requirements.policy == ModelPolicy::default())
        }
        ClusterMessage::Leave { .. } => true,
    }
}

impl ClusterEnvelope {
    /// Signs an envelope with the sender's endpoint key and optional admission secret.
    pub fn seal(
        sender_key: &SecretKey,
        incarnation: u64,
        generation: u64,
        message: ClusterMessage,
        admission_secret: Option<&[u8]>,
    ) -> Result<Self, ClusterError> {
        let sender = NodeId::from_endpoint_id(sender_key.public());
        let legacy = LegacyClusterMessage::from_message(&message);
        // The single HMAC field stays on the step-1 body so old peers admit new peers;
        // schema-2 signatures cover the added fields.
        let hmac = admission_secret
            .map(|secret| {
                let body = serde_json::to_vec(&LegacyHmacBody {
                    sender: &sender,
                    incarnation,
                    generation,
                    message: &legacy,
                })
                .map_err(|error| ClusterError::MalformedMessage(error.to_string()))?;
                Ok(hex_encode(&hmac_bytes(secret, &body)))
            })
            .transpose()?;
        let signed_legacy = legacy_signed_bytes(&sender, incarnation, generation, &legacy, &hmac)?;
        let signature = sender_key.sign(&signed_legacy);
        let signed_v2 = signed_bytes_v2(&sender, incarnation, generation, &message, &hmac)?;
        let signature_v2 = Some(sender_key.sign(&signed_v2));
        Ok(Self {
            sender,
            incarnation,
            generation,
            message,
            hmac,
            signature,
            schema: CURRENT_SCHEMA,
            signature_v2,
        })
    }

    /// Encodes this signed envelope for gossip broadcast.
    pub fn to_bytes(&self) -> Result<Vec<u8>, ClusterError> {
        serde_json::to_vec(self).map_err(|error| ClusterError::MalformedMessage(error.to_string()))
    }

    /// Decodes a gossip message body.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ClusterError> {
        serde_json::from_slice(bytes)
            .map_err(|error| ClusterError::MalformedMessage(error.to_string()))
    }
}

fn legacy_signed_bytes(
    sender: &NodeId,
    incarnation: u64,
    generation: u64,
    legacy: &LegacyClusterMessage,
    hmac: &Option<String>,
) -> Result<Vec<u8>, ClusterError> {
    serde_json::to_vec(&LegacySignedBody {
        sender,
        incarnation,
        generation,
        message: legacy,
        hmac,
    })
    .map_err(|error| ClusterError::MalformedMessage(error.to_string()))
}

fn signed_bytes_v2(
    sender: &NodeId,
    incarnation: u64,
    generation: u64,
    message: &ClusterMessage,
    hmac: &Option<String>,
) -> Result<Vec<u8>, ClusterError> {
    serde_json::to_vec(&SignedBodyV2 {
        schema: CURRENT_SCHEMA,
        sender,
        incarnation,
        generation,
        message,
        hmac,
    })
    .map_err(|error| ClusterError::MalformedMessage(error.to_string()))
}

fn verify_envelope(envelope: &ClusterEnvelope) -> Result<(), ClusterError> {
    let public_key = envelope.sender.to_endpoint_id()?;
    let legacy = LegacyClusterMessage::from_message(&envelope.message);
    match envelope.schema {
        0 | 1 => {
            if !message_is_legacy(&envelope.message) {
                return Err(ClusterError::MalformedMessage(
                    "legacy cluster envelope contains schema-2 fields".into(),
                ));
            }
            let signed = legacy_signed_bytes(
                &envelope.sender,
                envelope.incarnation,
                envelope.generation,
                &legacy,
                &envelope.hmac,
            )?;
            public_key
                .verify(&signed, &envelope.signature)
                .map_err(|_| ClusterError::InvalidSignature(envelope.sender.clone()))
        }
        CURRENT_SCHEMA => {
            let Some(signature_v2) = &envelope.signature_v2 else {
                return Err(ClusterError::MalformedMessage(
                    "schema-2 cluster envelope is missing signature_v2".into(),
                ));
            };
            let signed_v2 = signed_bytes_v2(
                &envelope.sender,
                envelope.incarnation,
                envelope.generation,
                &envelope.message,
                &envelope.hmac,
            )?;
            public_key
                .verify(&signed_v2, signature_v2)
                .map_err(|_| ClusterError::InvalidSignature(envelope.sender.clone()))?;
            let signed_legacy = legacy_signed_bytes(
                &envelope.sender,
                envelope.incarnation,
                envelope.generation,
                &legacy,
                &envelope.hmac,
            )?;
            public_key
                .verify(&signed_legacy, &envelope.signature)
                .map_err(|_| ClusterError::InvalidSignature(envelope.sender.clone()))
        }
        other => Err(ClusterError::MalformedMessage(format!(
            "unsupported cluster envelope schema {other}"
        ))),
    }
}

pub(crate) fn hmac_bytes(secret: &[u8], body: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC accepts keys of any length");
    mac.update(body);
    mac.finalize().into_bytes().to_vec()
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

fn hex_decode(encoded: &str) -> Option<Vec<u8>> {
    if !encoded.len().is_multiple_of(2) {
        return None;
    }
    let raw = encoded.as_bytes();
    let mut bytes = Vec::with_capacity(raw.len() / 2);
    for index in (0..raw.len()).step_by(2) {
        let high = hex_value(raw[index])?;
        let low = hex_value(raw[index + 1])?;
        bytes.push((high << 4) | low);
    }
    Some(bytes)
}

const fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Who may join the cluster: explicit node ids and/or a shared join secret.
#[derive(Debug, Clone)]
pub struct AdmissionPolicy {
    allowed_peers: BTreeSet<NodeId>,
    join_secret: Option<Vec<u8>>,
}

impl AdmissionPolicy {
    /// Creates an admission policy.
    ///
    /// At least one of an allowlist or join secret is required so unknown peers are
    /// rejected by default.
    pub fn new(
        allowed_peers: impl IntoIterator<Item = NodeId>,
        join_secret: Option<String>,
    ) -> Result<Self, ClusterError> {
        let allowed_peers: BTreeSet<NodeId> = allowed_peers.into_iter().collect();
        let join_secret = join_secret
            .filter(|secret| !secret.is_empty())
            .map(String::into_bytes);
        if allowed_peers.is_empty() && join_secret.is_none() {
            return Err(ClusterError::InvalidConfig(
                "cluster requires allowed_peers or a join secret so unknown peers are rejected"
                    .into(),
            ));
        }
        Ok(Self {
            allowed_peers,
            join_secret,
        })
    }

    /// Returns the explicitly allowed node ids.
    #[must_use]
    pub fn allowed_peers(&self) -> &BTreeSet<NodeId> {
        &self.allowed_peers
    }

    /// Returns the shared admission secret, when configured.
    #[must_use]
    pub fn join_secret(&self) -> Option<&[u8]> {
        self.join_secret.as_deref()
    }

    /// Validates admission for a sender that has already passed signature verification.
    pub(crate) fn admit(
        &self,
        sender: &NodeId,
        unsigned_body: &[u8],
        proof: Option<&str>,
    ) -> Result<(), ClusterError> {
        if self.allowed_peers.contains(sender) {
            return Ok(());
        }
        let Some(secret) = &self.join_secret else {
            return Err(ClusterError::UnknownPeer(sender.clone()));
        };
        let Some(proof) = proof else {
            return Err(ClusterError::UnknownPeer(sender.clone()));
        };
        let Some(proof_bytes) = hex_decode(proof) else {
            return Err(ClusterError::InvalidProof(sender.clone()));
        };
        let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC accepts keys of any length");
        mac.update(unsigned_body);
        mac.verify_slice(&proof_bytes)
            .map_err(|_| ClusterError::InvalidProof(sender.clone()))
    }
}

/// Outcome of applying one gossip envelope to local cluster state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReceiveOutcome {
    /// A previously unknown node joined.
    Joined(NodeId),
    /// A known node updated its advertisement.
    Updated(NodeId),
    /// A known node left.
    Left(NodeId),
    /// A duplicate, stale, or redundant message was ignored.
    Ignored,
}

#[derive(Debug, Clone)]
struct PeerRecord {
    advertisement: Option<NodeAdvertisement>,
    incarnation: u64,
    generation: u64,
    last_seen_ms: u64,
    left: bool,
}

impl PeerRecord {
    fn alive(&self, now_ms: u64, timeout_ms: u64) -> bool {
        !self.left
            && self.advertisement.is_some()
            && now_ms.saturating_sub(self.last_seen_ms) <= timeout_ms
    }
}

/// Local materialized cluster view built from signed gossip advertisements.
#[derive(Debug, Clone)]
pub struct ClusterState {
    local: NodeId,
    admission: AdmissionPolicy,
    peer_timeout_ms: u64,
    local_advertisement: NodeAdvertisement,
    local_generation: u64,
    peers: BTreeMap<NodeId, PeerRecord>,
    seen_incarnations: BTreeMap<NodeId, BTreeMap<u64, u64>>,
}

impl ClusterState {
    /// Creates state with this node's initial advertisement.
    pub fn new(
        local_advertisement: NodeAdvertisement,
        admission: AdmissionPolicy,
        peer_timeout_ms: u64,
    ) -> Result<Self, ClusterError> {
        if local_advertisement.id.as_str().is_empty() {
            return Err(ClusterError::InvalidNodeId("empty".into()));
        }
        let local = local_advertisement.id.clone();
        Ok(Self {
            local,
            admission,
            peer_timeout_ms,
            local_advertisement,
            local_generation: 1,
            peers: BTreeMap::new(),
            seen_incarnations: BTreeMap::new(),
        })
    }

    /// Identifier of this node.
    #[must_use]
    pub fn local_node(&self) -> &NodeId {
        &self.local
    }

    /// Admission policy applied to received envelopes.
    #[must_use]
    pub fn admission(&self) -> &AdmissionPolicy {
        &self.admission
    }

    /// Local node advertisement.
    #[must_use]
    pub fn local_advertisement(&self) -> &NodeAdvertisement {
        &self.local_advertisement
    }

    /// Current outgoing generation for the local node.
    #[must_use]
    pub const fn local_generation(&self) -> u64 {
        self.local_generation
    }

    /// Mutates the local advertisement and advances its generation.
    pub fn update_local(&mut self, update: impl FnOnce(&mut NodeAdvertisement)) -> u64 {
        update(&mut self.local_advertisement);
        self.local_generation = self.local_generation.saturating_add(1);
        self.local_generation
    }

    /// Validates and applies a signed envelope received from gossip.
    pub fn receive(
        &mut self,
        envelope: ClusterEnvelope,
        now_ms: u64,
    ) -> Result<ReceiveOutcome, ClusterError> {
        let sender = envelope.sender.clone();
        verify_envelope(&envelope)?;
        let legacy = LegacyClusterMessage::from_message(&envelope.message);
        let unsigned = serde_json::to_vec(&LegacyHmacBody {
            sender: &sender,
            incarnation: envelope.incarnation,
            generation: envelope.generation,
            message: &legacy,
        })
        .map_err(|error| ClusterError::MalformedMessage(error.to_string()))?;
        self.admission
            .admit(&sender, &unsigned, envelope.hmac.as_deref())?;
        if sender == self.local {
            return Err(ClusterError::MalformedMessage(
                "received a cluster message claiming the local node id".into(),
            ));
        }
        match &envelope.message {
            ClusterMessage::Advertisement(advertisement) => {
                if advertisement.id != sender {
                    return Err(ClusterError::SenderMismatch {
                        sender,
                        advertised: advertisement.id.clone(),
                    });
                }
            }
            ClusterMessage::Leave { .. } => {}
        }
        let seen_incarnations = self.seen_incarnations.entry(sender.clone()).or_default();
        if let Some(record) = self.peers.get(&sender) {
            if record.incarnation == envelope.incarnation {
                if envelope.generation <= record.generation {
                    return Ok(ReceiveOutcome::Ignored);
                }
            } else if seen_incarnations.contains_key(&envelope.incarnation) {
                return Ok(ReceiveOutcome::Ignored);
            }
        } else if let Some(generation) = seen_incarnations.get(&envelope.incarnation)
            && envelope.generation <= *generation
        {
            return Ok(ReceiveOutcome::Ignored);
        }
        seen_incarnations
            .entry(envelope.incarnation)
            .and_modify(|generation| *generation = (*generation).max(envelope.generation))
            .or_insert(envelope.generation);
        let was_alive = self
            .peers
            .get(&sender)
            .is_some_and(|record| record.alive(now_ms, self.peer_timeout_ms));
        match envelope.message {
            ClusterMessage::Advertisement(advertisement) => {
                self.peers.insert(
                    sender.clone(),
                    PeerRecord {
                        advertisement: Some(advertisement),
                        incarnation: envelope.incarnation,
                        generation: envelope.generation,
                        last_seen_ms: now_ms,
                        left: false,
                    },
                );
                Ok(if was_alive {
                    ReceiveOutcome::Updated(sender)
                } else {
                    ReceiveOutcome::Joined(sender)
                })
            }
            ClusterMessage::Leave { .. } => {
                self.peers.insert(
                    sender.clone(),
                    PeerRecord {
                        advertisement: None,
                        incarnation: envelope.incarnation,
                        generation: envelope.generation,
                        last_seen_ms: now_ms,
                        left: true,
                    },
                );
                Ok(if was_alive {
                    ReceiveOutcome::Left(sender)
                } else {
                    ReceiveOutcome::Ignored
                })
            }
        }
    }

    /// Removes peers whose heartbeat expired past the configured timeout.
    ///
    /// Returns nodes that were alive and are now considered gone.
    pub fn prune_expired(&mut self, now_ms: u64) -> Vec<NodeId> {
        let timeout = self.peer_timeout_ms;
        let mut expired = Vec::new();
        self.peers.retain(|node, record| {
            let stale = now_ms.saturating_sub(record.last_seen_ms) > timeout;
            if stale {
                if !record.left && record.advertisement.is_some() {
                    expired.push(node.clone());
                }
                false
            } else {
                true
            }
        });
        let live: BTreeSet<NodeId> = self.peers.keys().cloned().collect();
        self.seen_incarnations.retain(|node, _| live.contains(node));
        expired
    }

    /// Returns the healthy, non-draining advertisements in deterministic node order.
    #[must_use]
    pub fn healthy_nodes(&self, now_ms: u64) -> Vec<&NodeAdvertisement> {
        let mut nodes = Vec::new();
        if !self.local_advertisement.draining {
            nodes.push(&self.local_advertisement);
        }
        for (node, record) in &self.peers {
            if *node != self.local
                && record.alive(now_ms, self.peer_timeout_ms)
                && let Some(advertisement) = &record.advertisement
                && !advertisement.draining
            {
                nodes.push(advertisement);
            }
        }
        nodes
    }

    /// Returns a known advertisement, including draining peers, when it is still fresh.
    #[must_use]
    pub fn advertisement(&self, node: &NodeId, now_ms: u64) -> Option<&NodeAdvertisement> {
        if node == &self.local {
            return Some(&self.local_advertisement);
        }
        let record = self.peers.get(node)?;
        if record.left || now_ms.saturating_sub(record.last_seen_ms) > self.peer_timeout_ms {
            return None;
        }
        record.advertisement.as_ref()
    }

    /// Returns whether a node is currently healthy and eligible for new work.
    #[must_use]
    pub fn is_healthy(&self, node: &NodeId, now_ms: u64) -> bool {
        self.advertisement(node, now_ms)
            .is_some_and(|advertisement| !advertisement.draining)
    }

    /// Returns the fresh loaded model set advertised by a node, including draining peers.
    #[must_use]
    pub fn loaded_models(&self, node: &NodeId, now_ms: u64) -> Option<&BTreeSet<ModelKey>> {
        self.advertisement(node, now_ms)
            .map(|advertisement| &advertisement.loaded_models)
    }

    /// Returns all known node ids, including draining peers.
    #[must_use]
    pub fn known_nodes(&self) -> Vec<NodeId> {
        let mut nodes = vec![self.local.clone()];
        nodes.extend(self.peers.keys().cloned());
        nodes
    }

    /// Returns the union of desired model requirements advertised by live nodes.
    #[must_use]
    pub fn desired_models(&self, now_ms: u64) -> BTreeMap<ModelKey, ModelRequirements> {
        let mut desired = BTreeMap::new();
        merge_requirements(&mut desired, &self.local_advertisement.desired_models);
        for record in self.peers.values() {
            if record.left || now_ms.saturating_sub(record.last_seen_ms) > self.peer_timeout_ms {
                continue;
            }
            if let Some(advertisement) = &record.advertisement {
                merge_requirements(&mut desired, &advertisement.desired_models);
            }
        }
        desired
    }
}

fn merge_requirements(
    target: &mut BTreeMap<ModelKey, ModelRequirements>,
    incoming: &BTreeMap<ModelKey, ModelRequirements>,
) {
    for (model, requirements) in incoming {
        target
            .entry(model.clone())
            .and_modify(|existing| existing.merge(requirements))
            .or_insert(*requirements);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(byte: u8) -> SecretKey {
        SecretKey::from_bytes(&[byte; 32])
    }

    fn node_id(byte: u8) -> NodeId {
        NodeId::from_endpoint_id(key(byte).public())
    }

    fn advertisement(id: NodeId, memory_mb: u64) -> NodeAdvertisement {
        NodeAdvertisement {
            id,
            hardware: Hardware {
                cpu_cores: 4,
                memory_mb,
                gpus: Vec::new(),
            },
            loaded_models: BTreeSet::new(),
            load: NodeLoad::default(),
            desired_models: BTreeMap::new(),
            draining: false,
            free_slots: Default::default(),
            zone: None,
        }
    }

    fn state_for(byte: u8) -> ClusterState {
        let id = node_id(byte);
        let admission = AdmissionPolicy::new([node_id(2), node_id(3)], None).unwrap();
        ClusterState::new(advertisement(id, 1024), admission, 1_000).unwrap()
    }

    #[test]
    fn accepts_allowed_signed_ads_and_rejects_unknown_or_forged_peers() {
        let mut state = state_for(1);
        let joined_ad = advertisement(node_id(2), 2048);
        let envelope = ClusterEnvelope::seal(
            &key(2),
            1,
            1,
            ClusterMessage::Advertisement(joined_ad),
            None,
        )
        .unwrap();
        assert_eq!(
            state.receive(envelope.clone(), 100).unwrap(),
            ReceiveOutcome::Joined(node_id(2))
        );
        assert_eq!(
            state.receive(envelope, 200).unwrap(),
            ReceiveOutcome::Ignored
        );
        assert_eq!(state.healthy_nodes(200).len(), 2);

        // Node 4 is validly signed but not admitted.
        let unknown = ClusterEnvelope::seal(
            &key(4),
            1,
            1,
            ClusterMessage::Advertisement(advertisement(node_id(4), 512)),
            None,
        )
        .unwrap();
        let error = state.receive(unknown, 300).unwrap_err();
        assert!(matches!(error, ClusterError::UnknownPeer(_)));
        assert!(!state.known_nodes().contains(&node_id(4)));

        // A message claiming node 2 but signed with node 3's key is rejected.
        let mut forged = ClusterEnvelope::seal(
            &key(3),
            1,
            1,
            ClusterMessage::Advertisement(advertisement(node_id(2), 512)),
            None,
        )
        .unwrap();
        forged.sender = node_id(2);
        let error = state.receive(forged, 300).unwrap_err();
        assert!(matches!(error, ClusterError::InvalidSignature(_)));
    }

    #[test]
    fn shared_secret_admits_dynamic_peers_but_rejects_bad_proofs() {
        let admitted = AdmissionPolicy::new(Vec::new(), Some("cluster-secret".into())).unwrap();
        let mut state =
            ClusterState::new(advertisement(node_id(1), 1024), admitted, 1_000).unwrap();
        let good = ClusterEnvelope::seal(
            &key(9),
            1,
            1,
            ClusterMessage::Advertisement(advertisement(node_id(9), 512)),
            Some(b"cluster-secret"),
        )
        .unwrap();
        assert_eq!(
            state.receive(good, 100).unwrap(),
            ReceiveOutcome::Joined(node_id(9))
        );

        let bad = ClusterEnvelope::seal(
            &key(9),
            1,
            2,
            ClusterMessage::Advertisement(advertisement(node_id(9), 512)),
            Some(b"wrong-secret"),
        )
        .unwrap();
        assert!(matches!(
            state.receive(bad, 200).unwrap_err(),
            ClusterError::InvalidProof(_)
        ));
    }

    #[test]
    fn expiry_and_leave_remove_members_and_track_join_leave() {
        let mut state = state_for(1);
        let joined = ClusterEnvelope::seal(
            &key(2),
            1,
            1,
            ClusterMessage::Advertisement(advertisement(node_id(2), 1024)),
            None,
        )
        .unwrap();
        state.receive(joined, 10).unwrap();
        assert!(state.is_healthy(&node_id(2), 10));
        assert!(!state.is_healthy(&node_id(2), 2_000));
        assert_eq!(state.prune_expired(2_000), vec![node_id(2)]);
        assert!(state.advertisement(&node_id(2), 2_000).is_none());

        let rejoined = ClusterEnvelope::seal(
            &key(2),
            2,
            1,
            ClusterMessage::Advertisement(advertisement(node_id(2), 1024)),
            None,
        )
        .unwrap();
        state.receive(rejoined, 3_000).unwrap();
        let leave =
            ClusterEnvelope::seal(&key(2), 2, 2, ClusterMessage::Leave { reason: None }, None)
                .unwrap();
        assert_eq!(
            state.receive(leave, 3_100).unwrap(),
            ReceiveOutcome::Left(node_id(2))
        );
        assert!(!state.is_healthy(&node_id(2), 3_100));
        assert_eq!(state.healthy_nodes(3_100).len(), 1);
    }

    #[test]
    fn expired_leave_prunes_incarnation_history() {
        let mut state = state_for(1);
        let joined = ClusterEnvelope::seal(
            &key(2),
            10,
            1,
            ClusterMessage::Advertisement(advertisement(node_id(2), 1024)),
            None,
        )
        .unwrap();
        state.receive(joined, 100).unwrap();
        let leave =
            ClusterEnvelope::seal(&key(2), 10, 2, ClusterMessage::Leave { reason: None }, None)
                .unwrap();
        state.receive(leave, 150).unwrap();
        assert!(state.seen_incarnations.contains_key(&node_id(2)));
        assert!(state.prune_expired(1_200).is_empty());
        assert!(!state.peers.contains_key(&node_id(2)));
        assert!(!state.seen_incarnations.contains_key(&node_id(2)));
    }

    #[test]
    fn rejects_replayed_messages_from_older_incarnations() {
        let mut state = state_for(1);
        let first = ClusterEnvelope::seal(
            &key(2),
            10,
            1,
            ClusterMessage::Advertisement(advertisement(node_id(2), 1024)),
            None,
        )
        .unwrap();
        assert_eq!(
            state.receive(first, 100).unwrap(),
            ReceiveOutcome::Joined(node_id(2))
        );
        let restart = ClusterEnvelope::seal(
            &key(2),
            11,
            1,
            ClusterMessage::Advertisement(advertisement(node_id(2), 2048)),
            None,
        )
        .unwrap();
        assert_eq!(
            state.receive(restart, 200).unwrap(),
            ReceiveOutcome::Updated(node_id(2))
        );
        let replay_ad = ClusterEnvelope::seal(
            &key(2),
            10,
            99,
            ClusterMessage::Advertisement(advertisement(node_id(2), 1024)),
            None,
        )
        .unwrap();
        assert_eq!(
            state.receive(replay_ad, 300).unwrap(),
            ReceiveOutcome::Ignored
        );
        let replay_leave = ClusterEnvelope::seal(
            &key(2),
            10,
            100,
            ClusterMessage::Leave { reason: None },
            None,
        )
        .unwrap();
        assert_eq!(
            state.receive(replay_leave, 400).unwrap(),
            ReceiveOutcome::Ignored
        );
        let advertisement = state.advertisement(&node_id(2), 400).unwrap();
        assert_eq!(advertisement.hardware.memory_mb, 2048);
        assert!(state.is_healthy(&node_id(2), 400));
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct Step1ModelRequirements {
        memory_mb: u64,
        gpu_memory_mb: u64,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct Step1NodeAdvertisement {
        id: NodeId,
        hardware: Hardware,
        #[serde(default)]
        loaded_models: BTreeSet<ModelKey>,
        #[serde(default)]
        load: NodeLoad,
        #[serde(default)]
        desired_models: BTreeMap<ModelKey, Step1ModelRequirements>,
        #[serde(default)]
        draining: bool,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    enum Step1ClusterMessage {
        Advertisement(Step1NodeAdvertisement),
        Leave {
            #[serde(default)]
            reason: Option<String>,
        },
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct Step1ClusterEnvelope {
        sender: NodeId,
        incarnation: u64,
        generation: u64,
        message: Step1ClusterMessage,
        #[serde(default)]
        hmac: Option<String>,
        signature: Signature,
    }

    #[derive(Serialize)]
    struct Step1HmacBody<'a> {
        sender: &'a NodeId,
        incarnation: u64,
        generation: u64,
        message: &'a Step1ClusterMessage,
    }

    #[derive(Serialize)]
    struct Step1SignedBody<'a> {
        sender: &'a NodeId,
        incarnation: u64,
        generation: u64,
        message: &'a Step1ClusterMessage,
        hmac: &'a Option<String>,
    }

    fn step1_seal(
        sender_key: &SecretKey,
        incarnation: u64,
        generation: u64,
        message: Step1ClusterMessage,
        admission_secret: Option<&[u8]>,
    ) -> Vec<u8> {
        let sender = NodeId::from_endpoint_id(sender_key.public());
        let hmac = admission_secret.map(|secret| {
            let body = serde_json::to_vec(&Step1HmacBody {
                sender: &sender,
                incarnation,
                generation,
                message: &message,
            })
            .unwrap();
            hex_encode(&hmac_bytes(secret, &body))
        });
        let signed = serde_json::to_vec(&Step1SignedBody {
            sender: &sender,
            incarnation,
            generation,
            message: &message,
            hmac: &hmac,
        })
        .unwrap();
        let envelope = Step1ClusterEnvelope {
            sender,
            incarnation,
            generation,
            message,
            hmac,
            signature: sender_key.sign(&signed),
        };
        serde_json::to_vec(&envelope).unwrap()
    }

    fn step1_verify(bytes: &[u8], admission_secret: &[u8]) -> Step1ClusterEnvelope {
        let envelope: Step1ClusterEnvelope = serde_json::from_slice(bytes).unwrap();
        let unsigned = serde_json::to_vec(&Step1HmacBody {
            sender: &envelope.sender,
            incarnation: envelope.incarnation,
            generation: envelope.generation,
            message: &envelope.message,
        })
        .unwrap();
        assert_eq!(
            envelope.hmac.as_deref(),
            Some(hex_encode(&hmac_bytes(admission_secret, &unsigned)).as_str())
        );
        let signed = serde_json::to_vec(&Step1SignedBody {
            sender: &envelope.sender,
            incarnation: envelope.incarnation,
            generation: envelope.generation,
            message: &envelope.message,
            hmac: &envelope.hmac,
        })
        .unwrap();
        envelope
            .sender
            .to_endpoint_id()
            .unwrap()
            .verify(&signed, &envelope.signature)
            .expect("step-1 receiver must verify step-2 envelope");
        envelope
    }

    #[test]
    fn step1_and_step2_envelopes_verify_in_both_directions() {
        let asr = ModelKey::new("asr", "1");
        let step1_ad = Step1NodeAdvertisement {
            id: node_id(2),
            hardware: Hardware {
                cpu_cores: 4,
                memory_mb: 2_048,
                gpus: Vec::new(),
            },
            loaded_models: BTreeSet::new(),
            load: NodeLoad {
                active_requests: 3,
                queued_requests: 1,
            },
            desired_models: BTreeMap::from([(
                asr.clone(),
                Step1ModelRequirements {
                    memory_mb: 256,
                    gpu_memory_mb: 0,
                },
            )]),
            draining: false,
        };
        let step1_bytes = step1_seal(
            &key(2),
            1,
            1,
            Step1ClusterMessage::Advertisement(step1_ad),
            Some(b"secret"),
        );
        let mut step2_state = ClusterState::new(
            advertisement(node_id(1), 1024),
            AdmissionPolicy::new(Vec::new(), Some("secret".into())).unwrap(),
            1_000,
        )
        .unwrap();
        let parsed = ClusterEnvelope::from_bytes(&step1_bytes).unwrap();
        assert_eq!(parsed.schema, 0);
        assert!(parsed.signature_v2.is_none());
        assert_eq!(
            step2_state.receive(parsed, 100).unwrap(),
            ReceiveOutcome::Joined(node_id(2))
        );
        let received = step2_state.advertisement(&node_id(2), 100).unwrap();
        assert_eq!(received.hardware.memory_mb, 2_048);
        assert_eq!(received.load.active_requests, 3);
        assert!(received.free_slots.is_empty());
        assert_eq!(received.desired_models[&asr].policy, ModelPolicy::default());

        let mut step2_ad = advertisement(node_id(2), 4_096);
        step2_ad.zone = Some("zone-a".into());
        step2_ad.loaded_models.insert(asr.clone());
        step2_ad.free_slots.insert(
            asr.clone(),
            BTreeMap::from([(crate::capacity::WorkKind::Live, 3)]),
        );
        step2_ad.desired_models.insert(
            asr.clone(),
            ModelRequirements {
                memory_mb: 256,
                gpu_memory_mb: 0,
                policy: ModelPolicy::fixed(2),
            },
        );
        let step2_bytes = ClusterEnvelope::seal(
            &key(2),
            2,
            1,
            ClusterMessage::Advertisement(step2_ad),
            Some(b"secret"),
        )
        .unwrap()
        .to_bytes()
        .unwrap();
        let old_view = step1_verify(&step2_bytes, b"secret");
        let Step1ClusterMessage::Advertisement(old_ad) = old_view.message else {
            panic!("expected advertisement");
        };
        assert_eq!(old_ad.id, node_id(2));
        assert_eq!(old_ad.hardware.memory_mb, 4_096);
        assert_eq!(old_ad.desired_models[&asr].memory_mb, 256);

        let mut step2_view = ClusterState::new(
            advertisement(node_id(1), 1024),
            AdmissionPolicy::new(Vec::new(), Some("secret".into())).unwrap(),
            1_000,
        )
        .unwrap();
        step2_view
            .receive(ClusterEnvelope::from_bytes(&step2_bytes).unwrap(), 100)
            .unwrap();
        let received = step2_view.advertisement(&node_id(2), 100).unwrap();
        assert_eq!(received.zone.as_deref(), Some("zone-a"));
        assert_eq!(
            received.free_slots[&asr][&crate::capacity::WorkKind::Live],
            3
        );
        assert_eq!(received.desired_models[&asr].policy, ModelPolicy::fixed(2));
    }

    #[test]
    fn memory_and_gpu_requirements_are_checked_against_hardware() {
        let hardware = Hardware {
            cpu_cores: 8,
            memory_mb: 8_192,
            gpus: vec![GpuDevice {
                name: "gpu-0".into(),
                memory_mb: 12_288,
            }],
        };
        assert!(
            ModelRequirements {
                memory_mb: 4_096,
                gpu_memory_mb: 8_192,
                policy: ModelPolicy::default(),
            }
            .fits(&hardware)
        );
        assert!(
            !ModelRequirements {
                memory_mb: 4_096,
                gpu_memory_mb: 24_576,
                policy: ModelPolicy::default(),
            }
            .fits(&hardware)
        );
        assert!(
            !ModelRequirements {
                memory_mb: 16_384,
                gpu_memory_mb: 0,
                policy: ModelPolicy::default(),
            }
            .fits(&hardware)
        );
        assert_eq!(
            parse_gpus("24576, 0, 8192"),
            vec![
                GpuDevice {
                    name: "gpu-0".into(),
                    memory_mb: 24_576,
                },
                GpuDevice {
                    name: "gpu-2".into(),
                    memory_mb: 8_192,
                },
            ]
        );
    }
}
