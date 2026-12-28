## Iroh clustering and automatic placement (PR #87, issue #50)

- **Design amendment**: the unified platform design records that gossip carries only
  placement/load/session-affinity metadata, never jobs or sessions; Postgres stays the
  only authoritative durable store; weights still download directly from S3 into each
  node's verified cache; distributed KV-cache sharing stays out of scope.
- **Iroh crates**: adopted `iroh` 1.7.0 and `iroh-gossip` 0.103.0 (both require Rust 1.91;
  workspace toolchain is newer). `iroh-gossip` messages are not authenticated by the
  protocol, so `sap-cluster` wraps every payload in an Ed25519-signed envelope using the
  sender's endpoint key; admission additionally requires either an explicit node-id
  allowlist or a shared join secret HMAC. Envelopes include a random incarnation so a
  restarted node can rejoin immediately, plus a monotonic generation to ignore stale
  gossip. Cluster state tracks generation high-water marks per incarnation so replayed
  advertisements/leaves from a previous incarnation are rejected rather than overwriting
  the current one.
- **Serialization pitfall**: JSON map keys must be strings, so `ModelKey` serializes as
  `id@version` rather than a struct/object; otherwise `desired_models` maps fail to seal
  advertisements with "key must be a string".
- **Deterministic placement**: every node computes the same plan locally from gossiped
  advertisements (hardware fit filter, remaining aggregate memory/GPU capacity, least
  assigned models, then load, then node id), with ordered rendezvous fallbacks. Placement
  is intentionally independent of the local loaded set; depending on loaded models made
  join rebalancing oscillate between nodes.
- **Hardware and model requirements**: `Hardware::detect` queries `nvidia-smi`, then DRM
  VRAM sysfs, with `SAP_CLUSTER_GPU_MEMORY_MB` as an override. Model manifests may declare
  optional `memory_mb` / `gpu_memory_mb`; otherwise the server estimates runtime memory as
  twice the weight size plus 128 MiB overhead instead of trusting the download size.
- **Non-blocking reconciliation**: `ModelHost` load/unload runs in a separate single-flight
  task driven by a `watch` channel of the local desired model set, with a per-operation
  timeout (`model_operation_timeout`, default 300s), coalesced updates, and abort on
  shutdown. The gossip/heartbeat loop only computes placement and broadcasts state, so slow
  weight downloads cannot expire a node or hang `shutdown()`.
- **Session affinity**: `SessionRouter` pins a session while its primary is healthy and
  fails over to ordered healthy candidates on drain/leave/expiry. Candidate eligibility
  requires the node to be primary for every required model (fallback nodes do not load
  replicas), and the recorded fallback list is refreshed while the primary stays healthy.
  Server session attachment routes through `ClusterHandle::route_session`; in-memory state
  is rebuilt from Postgres/acknowledged input rather than migrated. If no node hosts all
  required models it returns `NoHealthyNode` without touching durable state.
- **Server wiring**: cluster mode loads a validated pipeline runtime without eagerly
  fetching/building models, exposes `RuntimeModelHost` to the cluster so placement actually
  loads and unloads per-model weight sets, advertises the dynamic loaded set, and falls
  back to loading all models locally if cluster startup fails. `[cluster]`/`SAP_CLUSTER_*`
  config is optional and disabled by default; any file setting (including relay/timing)
  implies enabled unless explicitly disabled. Allowed peers must parse as iroh endpoint
  keys. DNS TXT discovery logs and skips failed names/malformed entries while keeping peers
  from other names.
- **Verification**: unit tests cover admission/expiry/placement/session failover/incarnation
  replay/hardware requirements; a local in-process iroh test with two nodes on `127.0.0.1`
  (relay disabled) verifies join, automatic balanced model load/unload, rejection of a
  wrong-secret peer, takeover on graceful shutdown, and continued heartbeats/timeouts/
  shutdown while a model load is pending. Real multi-host relay/NAT, DNS TXT discovery
  against a live DNS server, and network-partition timing are not verified here.
