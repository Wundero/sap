# Iroh clustering and automatic model placement

Clustering is optional and self-contained in `crates/sap-cluster`. A single-node server
needs no cluster configuration, starts no iroh endpoint, and behaves exactly as before.

## Authority and scope

- **Postgres stays authoritative.** Gossip carries only node advertisements (hardware,
  loaded model versions, current load, desired model requirements, free slots, zones),
  placement plans, and session affinity/routing metadata. Jobs, work items, leases,
  fencing tokens, sessions, transcripts, audio, and credentials never travel over gossip.
  When a step runs on another node, only that step's request header, input audio/payload,
  output, and audit metadata travel over the dedicated encrypted remote-execution
  connection, never over gossip.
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
2. Stable-name discovery via `cluster.discovery_dns` / `SAP_CLUSTER_DISCOVERY_DNS`: each
   configured name is resolved fresh on every discovery tick through a DNS resolver
   abstraction (`DiscoveryResolver`; production uses hickory, tests use a fake resolver):
   - **TXT records** contain comma-separated seed entries. Entries may be `node_id`,
     `node_id@ip:port`, `node_id@relay-url`, or `node_id@host:port`; hostnames are
     resolved to A/AAAA addresses so nodes do not need hand-written per-node IPs.
   - **SRV records** give gateway target hosts and ports. A target host whose first DNS
     label is a valid iroh endpoint id (`<node_id>.host`) supplies the node id directly;
     otherwise a TXT record at the target host must contain `node_id` (or
     `node_id=<endpoint-id>`). Resolved target addresses are combined with the SRV port.
   - Multiple TXT/SRV records for the same node merge addresses; malformed or unresolvable
     entries are skipped without discarding valid peers.
   - Results are not cached in the cluster, so a removed DNS record disappears on the next
     tick. Initially discovered and dynamically discovered peers are both tracked for stale
     cleanup; left/expired peers also lose their remembered address, dynamic-join marker,
     and incarnation history, so a node that comes and goes leaves no stale entries behind.

Every gossip envelope contains an `incarnation`, monotonic `generation`, and payload
signed with the sender's Ed25519 iroh endpoint key. Receivers reject envelopes with an
invalid signature, a mismatched advertisement id, or an unadmitted sender. Admission is
either:

- an explicit allowlist (`cluster.allowed_peers` / `SAP_CLUSTER_ALLOWED_PEERS`), and/or
- a shared join secret (`cluster.secret` / `SAP_CLUSTER_SECRET`) whose HMAC proof is
  carried in the envelope.

At least one admission mechanism is required when clustering is enabled, so unknown peers
are rejected by default. The same policy gates remote model execution and gateway stream
forwarding with a shared-secret HMAC proof bound to the authenticated iroh requester id and
request header, so a node without the secret cannot join, ask for work, or forward client
sessions. Restarted nodes generate a new incarnation and rejoin immediately instead of
waiting for the previous incarnation to expire.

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
same routing decision for remote execution, and `ClusterHandle::remote_client` wires a
client that prefers the local service before falling back to routed peers.

The server wires `RuntimeModelHost` to its model pipeline runtime: loaded models are fetched
and built on demand, unloading drops the pipeline snapshot until its models are assigned
again, and live entry points (session streams, all live recording streams, and
conversation streams) route through `ClusterHandle::route_session`. A client that connects
to a non-owning gateway is forwarded to the owner over an encrypted node link (see
[Gateway session forwarding](#gateway-session-forwarding)); it no longer receives a 503.
Workers gate job claiming on the managed pipeline being fully loaded so a node without the
pipeline does not claim and fail recording jobs. Remote model execution is implemented at
the cluster protocol layer and server model-backend wiring is deferred (see below).


## Remote model execution

Any admitted node can ask another node to run one model step: live transcription, a
batch of clips, diarization, or word timing (`StepKind`). Each request also carries its
scheduling work class (`WorkKind`: live, correction, recording, live final) and the model
versions required by that step, so a pipeline's steps can run on different nodes. The
protocol lives in `crates/sap-cluster/src/remote.rs` and `remote_wire.rs`.

### Transport and framing

Remote requests use their own iroh ALPN (`/sap/remote/1`) and one bidirectional QUIC
stream per request, separate from the gossip topic and ALPN. After the request header and
admission proof are exchanged, the receiver returns `Accepted`, `Refused`, or `Failed`
before input is consumed. Accepted requests then exchange bounded length-prefixed frames:
client input chunks/end and server output chunks/completion or failure. The shared full
frame limit (`REMOTE_MAX_FRAME_BYTES`) and per-request header/chunk limits return a
structured `PayloadTooLarge` failure rather than silently closing the connection. No
audio or transcript bytes are ever placed in gossip advertisements or gossip messages.

Nodes learn known direct addresses of gossip neighbors when they become neighbors, so a
node that joined through a seed can also be dialed for remote execution. Initial and
dynamic discovery come from explicit seeds or stable-name DNS TXT/SRV records as described
under [Joining and admission](#joining-and-admission).

### Admission, compliance, capacity, and audit

- **Admission:** the receiver checks the authenticated iroh remote endpoint id against
  the cluster allowlist or verifies the shared-secret HMAC proof bound to the requester
  id and request header. Missing/wrong proofs are refused before compliance or capacity.
- **Compliance:** before consuming capacity, the executing node's `ComplianceGate` is
  checked with the request's effective requirements and the executor node id. Denied
  requests return `ComplianceDenied` and are not executed or audited.
- **Capacity and backpressure:** accepted requests acquire a `CapacityTracker` lease for
  every required model and work kind plus a global in-flight permit, both released as
  soon as execution finishes (before audit and final event delivery, which are bounded).
  `RemoteLimits` enforces maximum header/chunk/input sizes, batch total output size,
  cached-bytes budget, bounded internal channels (slow consumers backpressure the handler
  and sender), a total batch timeout, a reset-on-activity idle timeout for live streams,
  audit/finalize timeouts, handshake timeout, maximum concurrent requests and protocol
  connections, and dedup size/TTL. Refusals return `NodeFull` or `Overloaded` without
  consuming a slot. Output delivery is selected against the live idle deadline and
  `events_tx.closed()`, and activity is touched on successful delivery (not when a handler
  merely queues output), so a slow consumer times out instead of pinning capacity while
  healthy slow drains keep resetting the idle timer. Dropping a client execution stream
  cancels the receiver's handler and releases capacity; connection resets and truncated
  input streams (EOF without the input-end frame) set an out-of-band termination flag so
  the input stream yields `RemoteCancelled` once after any queued chunks regardless of
  channel fullness; protocol read errors preserve `RemoteLimit`/payload-limit detail and
  only stream/connection errors map to cancellation.
- **Live streams:** live requests do not cap or buffer total output (only per-chunk limits
  and bounded channels apply), and their idle timer resets on input/output activity.
  Live output is not retained for replay: a completed live request id caches only its
  completion/audit metadata. The client `RemoteExecution::recv` streams chunks without
  retaining them; only `collect` buffers up to the client output limit.
- **Idempotency:** every request has a caller-chosen `request_id`, scoped by the
  authenticated requester node id and bound to a canonical header hash. Reusing the id
  with a different requester is independent; reusing it with a different header is
  refused as `RequestConflict`. Completed non-live results and failures are cached for
  the TTL within a total cached-byte budget (oldest entries evicted, outputs larger than
  the budget are not cached); concurrent duplicates wait for the single in-progress
  execution and receive the same result. Cancellation/client-disconnect failures are
  marked as cancelled and are not cached, and their dedup reservation is abandoned before
  waiting on the audit sink, so a retry can run again without waiting for audit timeout.
  Cached replays take an in-flight permit and share one overall finalize deadline across
  all chunks and completion. Duplicate waiters cancel when their client connection
  closes. A refusal before execution does not poison the id for retry.
- **Audit attribution:** the receiver records a `RemoteAuditRecord` naming requester,
  executing `executor` node, request id, step/work kind, models, compliance
  requirements, and success/failure through `RemoteAuditSink`. The completion returned
  to the sender also carries that record.

### Sending and local preference

`RemoteClient` executes a request locally when the local advertisement is not draining,
holds every required model, and the local service accepts the slot. Otherwise it uses
`route_work` to order healthy assigned hosts by advertised free slots for that model/work
kind, skips the local node, and tries remote candidates in order. The configured timeout
is an overall deadline across local execution, candidate opens/retries, and buffered
collection. Only pre-input failures are retried with the same request id: retryable
refusals (`NodeFull`, `Overloaded`, `ComplianceDenied`) and transport/open errors or
open timeouts; `AllNodesFull` is returned when all candidates are full. A receiver
failure or timeout after acceptance (including a cached `RemoteOpen::Failed`) is returned
without trying another candidate, so accepted work and audit entries are not duplicated.
Live streams keep their input and retry only while the receiver refused or the open
failed/timed out before accepting, because input already consumed by an accepted stream
is not replayed.

### Integration points and deferred wiring

`ClusterOptions.remote` accepts a `RemoteRuntime` (`StepHandler`, `ComplianceGate`,
`RemoteAuditSink`, optional shared `CapacityTracker`, `RemoteLimits`). The server does
not attach a handler yet: #146's GPU/model backend must implement `StepHandler`, #147's
scheduling classes must map its limits and keep `LocalUpdate::free_slots` in sync with
the same `CapacityTracker`, and the server audit path should adapt `RemoteAuditRecord`
into the existing model audit records with the executor node in parameters. Until then,
remote execution is exercised by mock and local iroh tests; the protocol, capacity lease,
admission, compliance/audit hooks, and client routing are ready for that wiring without
adding #146/#147 dependencies to `sap-cluster`.

## Gateway session forwarding

Any gateway can accept a session, live recording, or conversation WebSocket and reach the
session's owning node. Gateway attach handlers authenticate the caller, authorize the
resource, validate compliance profiles, reserve connection quota, and compute the session
route. If this node owns the session, the existing in-process WebSocket handler runs
unchanged. Otherwise the gateway opens an encrypted iroh connection with its own ALPN
(`/sap/forward/1`) and hands the stream to the owner through bounded frames.

- **Admission and ownership:** the owner checks the authenticated iroh requester id
  against the cluster allowlist or verifies the shared-secret `sap-forward-v1` HMAC proof
  bound to the requester and canonical request header, then runs `ForwardHandler::accept`
  before sending `Accepted`. The server handler resolves the resource and rejects missing
  resources or sessions this node does not own during `accept`, before the gateway
  upgrades the client socket. Refusals return structured `ForwardRefusal` values
  (`Unauthorized`, `InvalidProof`, `InvalidRequest`, `Unavailable`, `Overloaded`) and no
  frames flow. An exhausted active connection limit returns structured `Overloaded` after
  a capped pre-admission read; a separate bounded front-door semaphore (two permits per
  configured connection) bounds all handshake/overflow tasks and closes immediately when
  exhausted, so unauthenticated peers cannot spawn unbounded read tasks or force large
  pre-admission allocations (request frames are capped at `max_header_bytes`). The handshake
  timeout covers request reading, early refusal writes, `accept`, and the `Accepted`
  response. On the owner, the handler pre-checks resource existence, destination
  availability, and local session ownership and validates backends against the owner's
  pipeline/compliance settings; the gateway only checks the configured compliance profiles
  (it need not have the pipeline loaded).
- **Bounded streaming:** forwarded WebSocket text/binary/ping/pong/close messages use
  `ForwardLimits` (default header 64 KiB, frame 1 MiB, channel capacity 8, max 64
  connections, 10 s handshake, 300 s idle timeout reset on activity in either direction).
  Bounded channels apply backpressure to slow clients/owners; oversized headers/frames,
  idle connections, and excess connections close with an error. On client close or
  disconnect the bridge flushes queued client→owner frames (chunks, drafts, finalize) and
  waits bounded grace for the owner to finish before dropping the encrypted connection.
  Dropping either side closes the link and releases its permit.
- **Header fields:** the header carries a request id, stream kind (session/recording/
  conversation), owner tenant/app, durable resource id, `after` cursor, optional absolute
  credential expiry, and optional user reference for quota accounting. Session streams
  forward the caller grant's expiry and `user_ref` consistently with live recordings and
  conversations. Audio/transcripts never enter gossip; only the frame payloads cross the
  dedicated encrypted connection.
- **Deferred wiring:** server streaming is wired through `ForwardState`/`SessionForwardHandler`
  for API and worker-role nodes (worker-only nodes install state in `main` so they can own
  and serve forwarded sessions; this startup branch is code-wired but not process-tested in
  the integration harness); new stream kinds only need a new `ForwardKind` and handler arm.
  #146/#147 runtime changes are not required for forwarding.

## Cluster metrics

`ClusterHandle::metrics()` returns a `ClusterMetrics` snapshot keyed by model version, and
`GET /v1/cluster/metrics` exposes the same JSON (requires a member key with `metrics:read`
or an admin); a single-node server returns an empty `models` map. Each entry reports:

- `copies`: planned replicas in the current placement plan;
- `loaded_copies`: copies currently advertised as loaded on fresh nodes;
- `free_slots`: summed advertised free slots per work kind across healthy nodes;
- `refused_work`: capacity refusals (`NodeFull`) recorded by session/remote routing, counted
  per refusal for the affected model; the stateless `route_and_try` helper does not record
  metrics itself, while `SessionRouter`/`RemoteClient` production paths do;
- `moves`: node-set changes after a model first appears in a placement plan, including
  transitions to/from empty placement and removal from the plan (replica relocation,
  removal, or scale-out); initial placement and load changes do not increment it.

## Session affinity and recovery

A live session starts on the node chosen by two-choice free-slot routing across healthy
assigned replica hosts (active node first, ordered fallbacks after). While the active node
stays healthy the route is stable and load changes never move it. If the node drains,
fails, or misses heartbeats past `peer_timeout_ms`, the session fails over to another
healthy candidate; if no healthy node is available, routing returns an error and durable
work stays in Postgres for retry.

Session state is not migrated over the mesh. Connection-local buffering and decoder state
are discarded on disconnect/failover and rebuilt from Postgres and acknowledged input,
matching the existing reconnect contract. A client connected to a non-owner gateway is
forwarded over the encrypted link to the current owner; if the owner drains or fails the
forward connection closes, the client reconnects, and the gateway routes it to the new
owner. Durable jobs, sessions, transcripts, and audio remain unaffected.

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

Node B points at Node A's seed, or nodes join through a shared stable discovery name
(`discovery_dns` with TXT/SRV records) without hand-written per-node addresses. Each node
keeps its S3 model weight configuration; no weights are copied through the mesh.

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
  refusal, and any-gateway forwarding of session, live recording, and conversation streams
  through the encrypted iroh link (snapshot/chunk/stop round-trip, connection reuse and
  cleanup after close);
- forward protocol tests cover requester attribution, wrong/missing-secret and
  non-allowlisted rejection before the handler runs, handler refusals, allowlist
  acceptance, oversized header/frame limits, structured `Overloaded` connection caps with
  slot reuse after close, hanging-accept handshake timeout, and idle-timeout slot release;
  metrics tests cover per-model copies, loaded copies, free slots, refused work (including
  session routing refusals), removal/unplacement moves, and no moves for first placement or
  load-only plans, plus protected metrics auth/scope/disabled/empty/cluster endpoint tests;
- gateway forwarding tests cover owner pre-accept ownership/resource rejection, forwarded
  session grant expiry/user reference, initial-discovery stale cleanup, and flushing queued
  chunk/draft/finalize frames when the client closes immediately;
- stable-name discovery with a fake resolver covers hostname TXT resolution, SRV targets
  with label/target-TXT node ids, address merging, malformed/unresolvable skipping, and
  removal of stale records; a local iroh test joins a node using a hostname TXT record
  without a fixed seed; expiry prunes incarnation history; config validation remains covered;
- remote execution mocked-transport tests for request/response, audit executor node
  attribution, compliance denial, requester-scoped dedup and header-conflict rejection,
  cached requester preservation, cache byte budget/eviction, sequential and concurrent
  duplicate request ids, refusal retry without poisoning ids, transport/open failover,
  overall retry deadline, no retry after post-accept/cached failure, admission
  allowlist/secret proof rejection, input/output/in-flight limits, slow-consumer
  backpressure, live idle-timeout reset/expiry and delivery during slow drain, slow live
  consumer timeout/capacity release, live output above batch output limit and
  non-retaining client recv, slow-audit capacity release, dropped execution cancellation,
  cancellation not cached on retry, cancellation abandoning dedup before blocked audit,
  cached replay permit/finalize bounds with one overall deadline, local preference/
  fallback, timeout retry, all-full reporting, stream refusal input preservation,
  work-kind/model validation, and server execution timeout;
- local iroh remote-execution tests for routed request/response with compliance/audit
  executor attribution, chunked live streaming with idle reset and output above the batch
  cap, wrong/missing shared-secret rejection and valid-proof acceptance, allowlist and
  full/overloaded refusal frames, header/full-frame boundary structured limits, duplicate
  request replay/header conflict, handshake timeout and connection cap, dropped-stream
  cancellation/capacity release, duplicate waiter disconnect cancellation, truncated
  input-end audit failure including a slow handler draining a full channel, preserved
  oversized-input payload-limit errors, and oversized-input failure over the encrypted
  remote connection.

Not verified here (requires real multi-node deployment): NAT relay fallback across
networks, stable-name DNS TXT/SRV discovery against a real DNS server, clock/heartbeat
behavior under real network partitions, real model-backend remote execution through #146
handlers, cross-node request dedup beyond per-node caches, real model streaming through
forwarded connections with loaded backends, and cloud/Fargate/EC2 validation.
