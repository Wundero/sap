# Issue 153 Step 4: Stable Names, Gateway Forwarding, Metrics Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [x]`) syntax for tracking.

**Goal:** Let nodes join through stable discovery names with clean stale-entry removal and secret gating, route any WebSocket client to its session owner through an encrypted bounded iroh forward link instead of a 503, and expose per-model copies, free slots, refused work, and moves with updated docs.

**Architecture:** Move DNS SRV/TXT/hostname discovery behind a `DiscoveryResolver` trait in `sap-cluster` (hickory adapter stays in the server) so tests use a fake resolver; clean discovered/joined/memory-lookup/expiry state on leave/expiry. Add a `/sap/forward/1` iroh protocol with the same admission proof model as remote execution and bounded framed WebSocket message relay; server stream handlers take a small socket abstraction used by both axum WebSockets and forwarded channel sockets. Track placement moves and refused work in shared cluster metrics computed with per-model copies/free slots on demand.

**Tech Stack:** Rust 2024, tokio, iroh 1.7, axum 0.8 WebSockets, hickory-resolver 0.26 (server adapter only), serde/serde_json, existing `sap-cluster`/`sap-server`.

**Spec:** GitHub issue Wundero/sap#153 step 4, plus `docs/clustering.md`. No #146/#147 runtime wiring, no cloud/Fargate/EC2 verification, no real public DNS records.

## Global Constraints

- Work only in `/home/sam/repos/sap/worktrees/issue/153-join-forwarding` on `issue/153-join-forwarding`.
- Single-node/no-mesh mode keeps no iroh endpoint and no behavior change.
- No audio/transcripts in gossip; forwarded WebSocket frames travel only over the dedicated encrypted iroh forward connection with admission proof.
- `unsafe_code = deny`; clippy `-D warnings` on touched packages; format touched packages only.
- Preserve step 1–3 compatibility: existing seeds, TXT peer entries, remote execution protocol, placement/routing.

## Review Focus

- A removed/stale DNS record or a left/expired node must not leave address/join/incarnation entries that block or misroute later joins.
- Forward admission must reject wrong/missing secrets and non-admitted requester ids before running the owner handler; client auth stays on the gateway and owner verifies local ownership.
- Live forwarding must bound frame size and channel memory (backpressure) and enforce idle/handshake/connection limits; a slow consumer must time out rather than pin resources.
- Single-node/no-cluster streams and local-owner streams must continue using the existing WebSocket path unchanged.
- Metrics must increment refused work only on real capacity refusals and count placement changes without moving models on load changes.

---

### Task 1: Stable-name discovery and stale-entry cleanup

**Files:**
- Create: `crates/sap-cluster/src/discovery.rs`
- Modify: `crates/sap-cluster/src/lib.rs`
- Modify: `crates/sap-cluster/src/state.rs`
- Modify: `crates/sap-cluster/src/runtime.rs`
- Modify: `services/sap/src/cluster.rs`
- Test: `crates/sap-cluster/src/discovery.rs`, `crates/sap-cluster/src/state.rs`, `crates/sap-cluster/tests/iroh_local.rs`

**Interfaces:**
- Produces in `sap-cluster`: `DiscoveryResolver` (`txt`, `srv`, `addrs`), `ServiceTarget { host, port }`, `DnsDiscovery::new(names, resolver)` implementing `PeerDiscovery`. TXT entries support existing `node_id` / `node_id@ip:port` / `node_id@relay` and new `node_id@host:port` resolved through `DiscoveryResolver::addrs`. SRV target host either starts with a valid endpoint-key label `<node_id>.<host>` or has a TXT record at the target host containing its node id; port + resolved addresses become peer seeds. Results merge per node and are recomputed fresh each call.
- Runtime removes joined/memory-lookup state for peers that send Leave or expire, and removes stale discovered addresses when discovery no longer returns a still-unhealthy peer. `ClusterState::prune_expired` also drops incarnation history for removed peers.

- [x] Add failing discovery unit tests with a fake resolver for hostname TXT resolution, SRV + target TXT node id resolution, merging multiple addresses, skipping malformed/unresolvable entries, and record removal making the peer disappear on the next discovery.
- [x] Add failing state/runtime tests showing pruned/left nodes drop stale bookkeeping. Implement discovery module, hickory `DiscoveryResolver` adapter in `services/sap/src/cluster.rs`, runtime cleanup, and prune cleanup.

### Task 2: Encrypted bounded forward protocol in `sap-cluster`

**Files:**
- Create: `crates/sap-cluster/src/forward.rs`
- Create: `crates/sap-cluster/src/forward_wire.rs`
- Modify: `crates/sap-cluster/src/remote_wire.rs` (share frame codec helpers `pub(crate)`)
- Modify: `crates/sap-cluster/src/error.rs`, `crates/sap-cluster/src/lib.rs`, `crates/sap-cluster/src/runtime.rs`
- Test: `crates/sap-cluster/tests/forward_iroh.rs`

**Interfaces:**
- Produces: `ForwardKind { SessionStream, RecordingStream, ConversationStream }`, `ForwardRequestHeader { request_id, kind, tenant_id, app_id, resource_id, after, expires_at_ms, user_ref }`, `ForwardRefusal`, `ForwardFrame`, `ForwardLimits`, `ForwardSender::{send}`, `ForwardReceiver::{recv}`, `ForwardIo { sender, receiver }`, `ForwardHandler::{accept, run}`, `ForwardRuntime { handler, limits }`, `forward_proof`, `FORWARD_ALPN`, `ClusterOptions.forward: Option<ForwardRuntime>`, `ClusterHandle::forward_to(owner, header) -> Result<ForwardConnection, ClusterError>`, `ForwardConnection::{sender, recv}`.
- Admission: owner verifies requester id from authenticated iroh connection against allowlist or shared-secret HMAC over `sap-forward-v1\0 + requester + canonical header`. Handler `accept` runs before acceptance; refusals return structured `ForwardRefusal` and no handler frames flow. Limits default header 64 KiB, frame 1 MiB, channel capacity 8, max connections 64, handshake 10s, idle 300s.

- [x] Add failing local iroh tests with two/three nodes: valid secret forward relays text/binary frames both directions and calls handler with the requester/header; wrong or missing secret and non-allowlisted requester are refused before handler; oversized frame/header is refused; idle timeout closes and releases connection slots; owner handler refusal returns structured refusal.
- [x] Implement forward service/protocol, handshake, bounded pumps, idle/handshake/concurrency limits, runtime ALPN registration and `ClusterHandle::forward_to`.

### Task 3: Server any-gateway WebSocket forwarding

**Files:**
- Create: `services/sap/src/forward.rs`
- Modify: `services/sap/src/lib.rs`, `services/sap/src/session.rs`, `services/sap/src/recording_stream.rs`, `services/sap/src/conversations.rs`, `services/sap/src/cluster.rs`, `services/sap/src/main.rs`
- Test: `services/sap/tests/mesh_ownership.rs`

**Interfaces:**
- Produces `LiveSocket` socket abstraction implemented by axum `WebSocket` and `ChannelSocket` over `ForwardIo`; `SessionForwardHandler` implementing `ForwardHandler` with a shared `Arc<RwLock<Option<AppState>>>` installed after `AppState` exists; gateway helper that converts session/recording/conversation attach paths into `ForwardRequestHeader` and bridges `ForwardConnection` frames to the client WebSocket.
- Attach handlers: local owner keeps existing path; non-owner opens forward handshake before upgrade (errors map to 503); resource authorization/quotas/compliance validation stay on gateway; owner rechecks session route ownership locally and runs existing stream handlers over `ChannelSocket`.

- [x] Replace/extend mesh ownership integration test: start owner/non-owner clusters with forwarding installed; verify non-owner gateway reaches session, live recording (both drafts), and conversation streams through encrypted forwarding instead of 503 (snapshot received, a chunk is stored/acked). Add refused/closed forward connection cleanup assertion.
- [x] Refactor stream handlers to `LiveSocket` and implement server forward handler/gateway bridge/wiring, including owner sharing timestamp/user ref and bounded frame translation.

### Task 4: Remaining cluster metrics and server exposure

**Files:**
- Create: `crates/sap-cluster/src/metrics.rs`
- Modify: `crates/sap-cluster/src/lib.rs`, `crates/sap-cluster/src/runtime.rs`, `crates/sap-cluster/src/session.rs`, `crates/sap-cluster/src/remote.rs`, `crates/sap-cluster/src/routing.rs`
- Modify: `services/sap/src/api.rs`, `services/sap/src/auth.rs`, `services/sap/src/openapi.rs`
- Test: `crates/sap-cluster/src/metrics.rs`, `crates/sap-cluster/tests/mesh_simulation.rs`

**Interfaces:**
- Produces `ModelMetrics { copies, loaded_copies, free_slots, refused_work, moves }`, `ClusterMetrics { models }`, `ClusterHandle::{metrics, record_refusal}`; placement recomputation increments moves when a model's assigned node set changes; routing/session/remote capacity refusals increment refused work for affected models; snapshot sums advertised free slots per kind and counts planned/loaded copies. Server adds `GET /v1/cluster/metrics` behind `Action::MetricsRead` (`metrics:read`), returning an empty model map without a cluster.

- [x] Add failing tests: metrics snapshot reports copies/free slots; model placement node change increments moves while load changes do not; `NodeFull` retry increments refused work once per refusal for required models; route_checks snapshot map. Add server metrics route + OpenAPI sync.
- [x] Implement metrics tracker/snapshot, hooks, auth action, route, OpenAPI entry.

### Task 5: Documentation, verification, PR

**Files:**
- Modify: `docs/clustering.md`, `docs/platform-configuration.md`
- Create: `docs/discoveries/2026-12-30-issue-153-join-forwarding.md`

- [x] Document stable-name DNS TXT/SRV/hostname discovery, stale cleanup, forwarding protocol/admission/limits/bridge behavior, metrics endpoint/snapshot, deferred #146/#147 runtime wiring, and remaining cloud/manual items.
- [x] Run `cargo fmt` on `sap-cluster` and `sap-server`, `cargo test -p sap-cluster`, `cargo test -p sap-server --test mesh_ownership` (and server unit tests where DB available), `cargo clippy -p sap-cluster -p sap-server --all-targets -- -D warnings`; commit atomically, push branch, open PR against `issue/153-remote-execution` with `Refs #153`.
