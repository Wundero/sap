# Issue 153 Step 3: Remote Execution Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [x]`) syntax for tracking.

**Goal:** Let any admitted cluster node ask another to execute one model step (live transcription, batch clips, diarization, word timing) over a dedicated encrypted iroh connection, using per-model/per-kind capacity, local preference, safe request IDs, timeouts, compliance checks, and executor-node audit attribution while leaving audio/transcripts out of gossip.

**Architecture:** Add an iroh application protocol (`/sap/remote/1`) decoupled from gossip with length-prefixed control/data frames over bidirectional QUIC streams. A transport trait keeps client routing testable with an in-memory mock; the real transport uses `Endpoint::connect` + `open_bi`. `RemoteService` enforces admission, compliance, dedup, capacity leases, byte/chunk/concurrency limits, bounded channels, and timeouts; `RemoteClient` prefers the local service when the local node hosts the required models and has room, otherwise routes by `route_work` free slots and retries refusals.

**Tech Stack:** Rust 2024, tokio, iroh 1.7 endpoint/protocol, async-trait, serde/serde_json, sha2/hmac, futures-util, bytes, existing `sap-cluster` types.

**Spec:** GitHub issue Wundero/sap#153 step 3 bullets (remote execution), plus `docs/clustering.md` and step-2 discovery notes. #146 (GPU backend) and #147 (scheduling roles) are integration points only; do not add their server dependencies or handlers here.

## Global Constraints

- Work only in `/home/sam/repos/sap/worktrees/issue/153-remote-execution` on `issue/153-remote-execution`.
- No audio, transcripts, or results in gossip; remote payloads travel only over the dedicated encrypted iroh connection.
- Do not implement step-4 DNS auto-join or any-gateway session forwarding.
- Reuse `CapacityTracker`, `FreeCapacity`, `WorkKind`, `route_work`, and `ClusterHandle` state/placement; no server scheduling dependency not already in this branch.
- `unsafe_code = deny`; clippy `-D warnings` on touched packages; format touched packages only.
- `RemoteLimits` defaults cap header 64 KiB, chunk 64 KiB, input 64 MiB, output 16 MiB, in-flight 8, bounded channel 8, request timeout 30s, live timeout 300s, dedup 1024 entries / 5 min.

## Review Focus

- A duplicate request ID concurrently arriving on a receiver must execute once and both callers get the same result/failure; a refusal before execution must not poison the ID for retry.
- A client timeout or refusal retry must reuse the same request ID and not lose a live input stream when the receiver refused before accepting input.
- Local preference must not bypass compliance/capacity checks or run on a node whose advertisement lacks a required model.
- Admission proof must bind the authenticated sender and request header; allowlist and shared-secret paths must both reject non-members in mock and real iroh transports.
- Slow output consumers and oversized input/output/streams must apply backpressure or fail with bounded memory, and audit records must name the executing node.

---

### Task 1: Remote protocol types and service core

**Files:**
- Create: `crates/sap-cluster/src/remote.rs`
- Modify: `crates/sap-cluster/src/error.rs`
- Modify: `crates/sap-cluster/src/lib.rs`
- Test: `crates/sap-cluster/tests/remote_execution.rs`

**Interfaces:**
- Consumes: `AdmissionPolicy`, `CapacityTracker`, `ClusterError`, `ModelKey`, `NodeId`, `WorkKind`.
- Produces: `StepKind`, `RemoteRequestHeader`, `RemoteCompliance`, `ComplianceLevel`, `ComplianceProfile`, `ComplianceGate`, `RemoteAuditRecord`, `RemoteAuditSink`, `StepHandler`, `RemoteInput/Output`, `RemoteLimits`, `RemoteService::{new, accept, execute, start}`, `RemoteAccept`, `RemoteAccepted`, `RemoteServerEvent`, `RemoteCompletion`, `RemoteRefusal`, `RemoteFailure`, `RemoteEventStream`. `ClusterError::{RemoteRefused, RemoteFailed, RemoteTimeout}`.

- [x] Add failing mock service tests: request/response output and audit executor node; duplicate ID sequential + concurrent affects handler once; admission allowlist/secret rejection/acceptance; compliance denial; capacity full refusal; input/output size limits; bounded concurrent requests.
- [x] Implement types, dedup reservation/wait/cache, capacity lease, compliance gate, bounded channels and stream limits; verify tests fail before implementation and pass after.

### Task 2: Client routing, local preference, and retries

**Files:**
- Modify: `crates/sap-cluster/src/remote.rs`
- Test: `crates/sap-cluster/tests/remote_execution.rs`

**Interfaces:**
- Consumes: `RemoteService`, `RouteChoice` via `ClusterHandle::{state, placement, route_work}`, `Unix ms`.
- Produces: `RemoteTransport`, `RemoteOpen`, `RemoteAcceptedConnection`, `RemoteClientConfig`, `RemoteClient::{new, with_transport, execute_bytes, execute_stream}`, `RemoteExecution::{recv, collect}`, `RemoteCompleted`, `remote_proof`.

- [x] Add failing mock transport tests: local preferred when loaded+room; local full/lacking model falls to remote; NodeFull retry uses next free-slot candidate with same request ID; timeout retry; all full returns error; stream refusal preserves input; live stream concurrent input/output.
- [x] Implement local-first and route_work remote attempt loop, admission proof, timeout/deadline, refusal classification, stream/bytes paths.

### Task 3: Real iroh transport and runtime integration

**Files:**
- Create: `crates/sap-cluster/src/remote_wire.rs`
- Modify: `crates/sap-cluster/src/runtime.rs`
- Modify: `crates/sap-cluster/src/lib.rs`
- Test: `crates/sap-cluster/tests/remote_iroh.rs`

**Interfaces:**
- Consumes: runtime `Endpoint`/`Router`, `ClusterOptions`, `ClusterHandle`.
- Produces: `ClusterOptions.remote: Option<RemoteRuntime>`, `ClusterHandle::{remote_service, remote_transport, remote_client}`, `REMOTE_ALPN`, frame codec, `IrohRemoteTransport`.

- [x] Add failing local iroh tests: two nodes with same secret perform remote request/response and audit executor node; remote compliance gate sees executing node; remote live stream exchanges chunks before input ends; wrong secret/forged sender rejected; gossip advertisements contain no audio/transcript fields.
- [x] Add wire frames, server protocol handler, router ALPN registration, client transport; verify tests fail before implementation and pass after.

### Task 4: Documentation, discovery, verification, PR

**Files:**
- Modify: `docs/clustering.md`
- Create: `docs/discoveries/2026-12-30-issue-153-remote-execution.md`

- [x] Document remote execution protocol, limits, admission/compliance/audit, local preference/retry, deferred #146/#147 server wiring, and remaining step-4/cloud/manual items.
- [x] Run `cargo fmt` on `sap-cluster`, `cargo test -p sap-cluster`, `cargo clippy -p sap-cluster --all-targets -- -D warnings`, plus relevant `sap-server` check/test; commit atomically and open PR against `issue/153-mesh-replicas` with `Refs #153`.
