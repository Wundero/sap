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
- free work slots per model and work kind (`live`, `correction`, `recording`,
  `live_final`), suitable for mapping directly from the #147 scheduling classes;
- an optional availability zone (`cluster.zone` / `SAP_CLUSTER_ZONE`) used to spread
  replicas when known;
- desired models with their resource requirements and replica policy derived from the
  validated model registry and pipeline. Manifests may set explicit `memory_mb` and
  `gpu_memory_mb` requirements; when `memory_mb` is omitted, the server estimates runtime
  RAM as `2 × weight size + 128 MiB` (minimum 128 MiB) rather than treating the download
  size as total memory. An explicitly GPU-targeted `SAP_CANDLE_DEVICE` also makes native
  models advertise a GPU requirement.

## Replicas and placement

Every model declares a minimum and maximum number of copies (`min_copies`, `max_copies`),
defaulting to one copy. `max_copies` may be a fixed number or `all`/`every_capable_node`
for live models, which places one copy on every healthy node whose hardware can run the
pipeline. Configure overrides under `[cluster.model_copies]` keyed by `model@version` or
model id.

Every node computes the same placement locally from the advertised view: no central
scheduler and no placement service. Until remote model execution exists, a session or
recording needs every model of its pipeline on one node, so all models of the healthy
pipeline are colocated as one replica unit using the healthy nodes' advertised pipeline
set; requests from draining peers remain unplaced. A colocated pipeline uses the largest
minimum and smallest finite maximum across its models, clamped to the minimum. Only
healthy, non-draining nodes whose aggregate host and GPU capacity can hold the whole
pipeline are eligible, nodes advertising no pipeline are ignored for pipeline identity
and hosting, and nodes advertising different pipeline model sets during a mixed-version
upgrade are refused placement rather than being asked to load foreign models forever.
Models with no capable node remain unplaced rather than being assigned to an incapable
node.

Placement is stable: nodes already holding models from the pipeline are kept up to the
target copy count, and remaining replicas fill slots avoiding zones that already have a
replica before falling back to deterministic node id order. Advertised load and load
changes never affect placement, and joining nodes do not move loaded replicas (they only
add copies for all-capable or increased maximum policies). When a replica node leaves,
drains, or stops fitting, the plan replaces it; the old copy stays loaded until every
planned replacement has loaded the model so a new copy exists before the old one
disappears. Draining nodes keep their loaded models until they leave.

`ModelHost` receives load/unload actions for models assigned to/unassigned from the local
node. Reconciliation runs in a separate single-flight task with per-operation timeouts and
cancellation, so slow weight downloads or model loads never block gossip heartbeats or
shutdown.

## Free-slot routing

Routing chooses two suitable healthy replica hosts pseudo-randomly from the request id
and uses the one advertising more free slots for the requested model and work kind. The
ordered candidate list puts the winner first followed by the other sampled node and the
remaining suitable hosts. Missing free-slot entries from older nodes count as zero so they
still remain candidates but rank below nodes with reported capacity.

Receivers still enforce capacity locally (`CapacityTracker`): a node that becomes full
between advertisement and arrival returns `NodeFull`, and the sender retries the next
candidate (`route_and_try` / `SessionRouter::route_trying`). If every candidate refuses,
routing returns `AllNodesFull` and leaves durable work in Postgres for retry.

A new live session picks its node with the same two-choice free-slot routing for
`live` work. While its node remains healthy it stays pinned there regardless of load or
free-slot changes; if the node drains or fails, or refuses admission because it is full,
the session fails over to another suitable host. `ClusterHandle::route_work` exposes the
same routing decision for the later remote-execution step.

The server wires `RuntimeModelHost` to its model pipeline runtime: loaded models are fetched
and built on demand, unloading drops the pipeline snapshot until its models are assigned
again, and live entry points (session streams, all live recording streams, and
conversation streams) route through `ClusterHandle::route_session` so a node only serves
work whose required models it hosts. Workers gate job claiming on the managed pipeline
being fully loaded so a node without the pipeline does not claim and fail recording jobs.
Cross-node remote model execution and gateway forwarding are still not implemented: a
client that connects to a non-owning node is refused until those later steps exist, and
sessions fail over only when the owner drains or disappears and the client reconnects to
a healthy eligible host.

## Session affinity and recovery

A live session starts on the node chosen by two-choice free-slot routing across healthy
assigned replica hosts (active node first, ordered fallbacks after). While the active node
stays healthy the route is stable and load changes never move it. If the node drains,
fails, or misses heartbeats past `peer_timeout_ms`, the session fails over to another
healthy candidate; if no healthy node is available, routing returns an error and durable
work stays in Postgres for retry.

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
zone = "us-east-1a"

[cluster.model_copies."asr@1.0.0"]
min = 1
max = "all" # every capable node; intended for live models

[cluster.model_copies.recordings]
min = 1
max = 2
```

Node B points at Node A's seed (or both discover each other via DNS TXT). Each node keeps
its S3 model weight configuration; no weights are copied through the mesh.

## Verification

Implemented tests cover:

- signed admission, unknown/forged peer rejection, allowlist and shared-secret admission,
  expiry, leave, incarnation rejoin, and step-1/step-2 signature compatibility both ways;
- hardware filtering, deterministic colocated pipeline placement, aggregate capacity
  checks, per-model min/max and all-capable replica policies, conflicting pipeline policy
  convergence, zone spread, stable placement across load and join changes, replica
  trimming rank, fresh-peer multi-model load-before-unload, and leave/drain reassignment;
- two-choice free-slot routing, receiver-full refusal and sender retry, capacity lease
  release, session stickiness, failover on leave/drain/refusal, no-healthy-node error,
  recovery, and multi-model routing that refuses nodes which do not host the model;
- deterministic multi-node simulations covering full-node refusal/retry, replica spread,
  drain/leave failover, live pinning, fit loss, and a 100-node placement/routing run;
- a local multi-threaded iroh networking test with two nodes on `127.0.0.1` plus a
  wrong-secret third node: join, colocated model load/unload via `ModelHost`, draining
  that keeps models loaded while a peer takes over, rejection of the unknown peer,
  takeover after graceful shutdown, and continued heartbeats/timeout/shutdown while a
  model load is pending;
- server shutdown ordering that keeps cluster presence until drain tasks finish and bounds
  stalled mesh shutdown by the hard deadline, plus incompatible old/new model-set swapping
  without requiring old and new pipelines to coexist;
- worker claiming gated on managed pipeline readiness, mixed-version pipeline placement
  refusal, and stream ownership refusal for session, recording, and conversation streams;
- DNS TXT entry parsing skips malformed entries without discarding valid peers,
  incarnation replay rejection, dynamic runtime model load/unload, and config validation.

Not verified here (requires real multi-node deployment): NAT relay fallback across
networks, DNS TXT platform discovery against a real DNS server, clock/heartbeat behavior
under real network partitions, and multi-host model engine execution/forwarding.
