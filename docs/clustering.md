# Iroh clustering and automatic model placement

Clustering is optional and self-contained in `crates/sap-cluster`. A single-node server
needs no cluster configuration, starts no iroh endpoint, and behaves exactly as before.

## Authority and scope

- **Postgres stays authoritative.** Gossip carries only node advertisements (hardware,
  loaded model versions, current load, desired model requirements), placement plans, and
  session affinity/routing metadata. Jobs, work items, leases, fencing tokens, sessions,
  transcripts, audio, and credentials never travel over gossip or iroh.
- **Weights still come directly from S3.** Each node independently fetches, verifies, and
  caches model artifacts from the configured S3 bucket. Weights are never relayed through
  iroh or gossip.
- **Distributed KV cache is out of scope.** A session stays pinned to one healthy node;
  cross-node KV-cache sharing or migration is not implemented and should only be
  considered if profiling shows session affinity is insufficient.

## Joining and admission

A node has an iroh endpoint identity (stable if `cluster.key` / `SAP_CLUSTER_KEY` is set,
generated per process otherwise) and joins the `iroh-gossip` topic derived from
`cluster.topic`. With `relay = "default"` the endpoint uses iroh's relay and DNS/pkarr
address lookup; with `relay = "disabled"` it uses the minimal preset and only configured
seed/platform addresses, avoiding public relay and pkarr publication on private networks.

Bootstrap peers come from:

1. `cluster.seeds` / `SAP_CLUSTER_SEEDS`: entries of `node_id` or
   `node_id@addr[,addr...]`, where `addr` is a socket address or relay URL.
2. Platform discovery via `cluster.discovery_dns` / `SAP_CLUSTER_DISCOVERY_DNS`: DNS TXT
   records whose values are comma-separated seed entries in the same format. This covers
   platform-injected discovery (for example a platform DNS namespace) without adding
   per-platform adapters to the mesh.

Every gossip envelope contains an `incarnation`, monotonic `generation`, and payload
signed with the sender's Ed25519 iroh endpoint key. Receivers reject envelopes with an
invalid signature, a mismatched advertisement id, or an unadmitted sender. Admission is
either:

- an explicit allowlist (`cluster.allowed_peers` / `SAP_CLUSTER_ALLOWED_PEERS`), and/or
- a shared join secret (`cluster.secret` / `SAP_CLUSTER_SECRET`) whose HMAC proof is
  carried in the envelope.

At least one admission mechanism is required when clustering is enabled, so unknown peers
are rejected by default. Restarted nodes generate a new incarnation and rejoin immediately
instead of waiting for the previous incarnation to expire.

## Advertisements and placement

Each node advertises:

- hardware: logical CPU cores, host memory MiB, and detected accelerators (NVIDIA via
  `nvidia-smi`, DRM VRAM sysfs fallback, or `SAP_CLUSTER_GPU_MEMORY_MB` as a comma-separated
  MiB override);
- currently loaded model versions — in cluster mode the server starts with no models
  built and updates this set only after a `ModelHost` load/unload succeeds;
- active/queued request load (the server wraps transcribers to report active requests);
- desired models and their requirements derived from the validated model registry and
  pipeline. Manifests may set explicit `memory_mb` and `gpu_memory_mb` requirements; when
  `memory_mb` is omitted, the server estimates runtime RAM as `2 × weight size + 128 MiB`
  (minimum 128 MiB) rather than treating the download size as total memory. An explicitly
  GPU-targeted `SAP_CANDLE_DEVICE` also makes native models advertise a GPU requirement.

Every node computes the same placement locally from the advertised view: no central
scheduler and no placement service. Until remote model execution exists, a session or
recording needs every model of its pipeline on one node, so all models of the healthy
pipeline are placed together as one unit using the healthy nodes' advertised pipeline
set; requests from draining peers remain unplaced. Only healthy, non-draining nodes whose
aggregate host and GPU capacity can hold the whole pipeline are eligible, nodes
advertising no pipeline are ignored for pipeline identity and hosting, and nodes
advertising different pipeline model sets during a mixed-version upgrade are refused
placement rather than being asked to load foreign models forever. A node already holding
models from the pipeline is preferred, then the lowest node id; advertised load does not
affect placement. Fallback nodes are ordered deterministically by rendezvous hash. Models
with no capable node remain unplaced rather than being assigned to an incapable node.

When a node joins, leaves, expires, or drains, nodes recompute the plan. Load changes do
not move or unload models. `ModelHost` receives load/unload actions for models assigned
to/unassigned from the local node. Reconciliation runs in a separate single-flight task
with per-operation timeouts and cancellation, so slow weight downloads or model loads never
block gossip heartbeats or shutdown.

The server wires `RuntimeModelHost` to its model pipeline runtime: loaded models are fetched
and built on demand, unloading drops the pipeline snapshot until its models are assigned
again, and live entry points (session streams, all live recording streams, and
conversation streams) route through `ClusterHandle::route_session` so a node only serves
work whose required models it is primary for. Workers gate job claiming on the managed
pipeline being fully loaded so a node without the pipeline does not claim and fail
recording jobs. Cross-node remote model execution and gateway forwarding are still not
implemented: a client that connects to a non-owning node is refused until those later
steps exist, and sessions fail over only when the owner drains or disappears and the client
reconnects to a healthy eligible host.

## Session affinity and recovery

A live session is routed with deterministic rendezvous ordering across healthy eligible
nodes (active node first, ordered fallbacks after). While the active node stays healthy
the route is stable. If the node drains, fails, or misses heartbeats past
`peer_timeout_ms`, the session fails over to the next healthy candidate; if no healthy
node is available, routing returns an error and durable work stays in Postgres for retry.

Session state is not migrated over the mesh. Connection-local buffering and decoder state
are discarded on disconnect/failover and rebuilt from Postgres and acknowledged input,
matching the existing reconnect contract. Durable jobs, sessions, transcripts, and audio
remain unaffected.

## Draining and shutdown

On `SIGTERM`, the server marks itself draining in the mesh before waiting for local API
and worker tasks to finish or reach the shutdown deadline. It leaves the mesh only after
those tasks finish or the hard deadline aborts them, and leaving the mesh itself is also
bounded by that hard deadline. A draining node keeps its models loaded until it leaves,
even if a load finishes after draining starts, and healthy peers exclude it from new
placements and session routing.

## Mesh loss and durability

Losing the mesh never loses durable work:

- jobs/work items are claimed and renewed by workers from Postgres with leases and
  fencing tokens, independent of cluster membership;
- sessions, transcripts, audio metadata, and grants live in Postgres/object storage;
- a node continues serving its existing work standalone if gossip or iroh fails, and the
  server logs cluster startup/runtime failures and keeps running;
- when connectivity returns, advertisements and placement recompute from fresh state.

## Configuration

See [platform-configuration.md](platform-configuration.md) for the `[cluster]` table and
`SAP_CLUSTER_*` environment variables. Example two-node shared-secret setup:

```toml
[cluster]
topic = "sap"
seeds = ["<node-b-endpoint-id>@10.0.0.12:4000"]
secret = "use-a-secret-manager-in-production"
```

Node B points at Node A's seed (or both discover each other via DNS TXT). Each node keeps
its S3 model weight configuration; no weights are copied through the mesh.

## Verification

Implemented tests cover:

- signed admission, unknown/forged peer rejection, allowlist and shared-secret admission,
  expiry, leave, and incarnation rejoin;
- hardware filtering, deterministic colocated pipeline placement, aggregate capacity
  checks, stable placement across load and join changes, and leave/drain reassignment;
- session stickiness, failover on leave/drain, no-healthy-node error, recovery, and
  multi-model routing that refuses hardware fallback nodes which do not host the model;
- a local multi-threaded iroh networking test with two nodes on `127.0.0.1` plus a
  wrong-secret third node: join, colocated model load/unload via `ModelHost`, draining
  that keeps models loaded while a peer takes over, rejection of the unknown peer,
  takeover after graceful shutdown, and continued heartbeats/timeout/shutdown while a
  model load is pending;
- server shutdown ordering that keeps cluster presence until drain tasks finish and bounds
  stalled mesh shutdown by the hard deadline;
- worker claiming gated on managed pipeline readiness, mixed-version pipeline placement
  refusal, and stream ownership refusal for session, recording, and conversation streams;
- DNS TXT entry parsing skips malformed entries without discarding valid peers,
  incarnation replay rejection, dynamic runtime model load/unload, and config validation.

Not verified here (requires real multi-node deployment): NAT relay fallback across
networks, DNS TXT platform discovery against a real DNS server, clock/heartbeat behavior
under real network partitions, and multi-host model engine execution/forwarding.
