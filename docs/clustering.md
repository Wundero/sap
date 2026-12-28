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

- hardware: logical CPU cores, host memory MiB, and optional accelerator memory from
  `SAP_CLUSTER_GPU_MEMORY_MB` (comma-separated MiB values);
- currently loaded model versions;
- active/queued request load (the server wraps transcribers to report active requests);
- desired models and their requirements derived from the validated model registry and
  pipeline.

Every node computes the same placement locally from the advertised view: no central
scheduler and no placement service. The algorithm filters healthy, non-draining nodes by
model hardware requirements, then assigns each model to the eligible node with the fewest
already-assigned models, then lowest advertised load, then lowest node id. Fallback nodes
are ordered deterministically by rendezvous hash. Because every node recomputes from
gossiped state without depending on its previous local loaded set, concurrent decisions
converge rather than racing.

When a node joins, leaves, expires, drains, or changes load, nodes recompute the plan.
`ModelHost` receives load/unload actions for models assigned to/unassigned from the local
node. The `sap-cluster` runtime handles these actions automatically; models with no
capable node remain unplaced rather than being assigned to an incapable node.

The server advertises hardware, configured pipeline models, and request load, and computes
the placement plan. Wiring a single server pipeline across multiple nodes (remote model
execution/proxy) is the next integration step; the cluster crate already exposes the
`ModelHost` hook and reconciliation loop used by the automatic placement tests.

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
- hardware filtering, deterministic placement, load balancing, join rebalance/unload, and
  leave reassignment;
- session stickiness, failover on leave/drain, no-healthy-node error, and recovery;
- a local multi-threaded iroh networking test with two nodes on `127.0.0.1` plus a
  wrong-secret third node: join, automatic model load/unload balancing via `ModelHost`,
  rejection of the unknown peer, and takeover after graceful shutdown.

Not verified here (requires real multi-node deployment): NAT relay fallback across
networks, DNS TXT platform discovery against a real DNS server, clock/heartbeat behavior
under real network partitions, and multi-host model engine execution/forwarding.
