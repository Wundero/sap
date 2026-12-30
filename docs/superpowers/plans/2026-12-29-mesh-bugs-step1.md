# Mesh Bug Fixes (Step 1 of #153) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix the four existing iroh mesh bugs that do not require the later multi-copy, remote-execution, or DNS auto-join redesign.

**Architecture:** Keep one primary copy per model for now, but place all models of the deployment pipeline together on one capable node, prefer the node already holding them so load/join changes never move or unload models, advertise draining before shutdown and keep models loaded while draining, and route live-session entry points through the session owner check.

**Tech Stack:** Rust, Tokio, iroh gossip, `sap-cluster`, `services/sap`.

**Spec:** GitHub issue Wundero/sap#153 (step 1 scope only).

## Global Constraints

- Do not implement multi-copy routing, remote model execution, free-slot reporting, or DNS auto-join.
- Sessions still require all pipeline models on one node until step 3.
- Gossip still carries no audio or transcripts.
- Keep Postgres authoritative.

## Review Focus

- A node that is draining must not unload its models before shutdown or hand them off early.
- Load changes and joining nodes must not move models or trigger unloads on a node already holding the pipeline.
- A pipeline that cannot fit wholly on any node must not be partially placed.
- Live recording and conversation streams must use the same ownership routing as session streams.
- A node with no required models or no managed pipeline must stay usable without cluster model state.

---

### Task 1: Stable colocated pipeline placement

**Files:**
- Modify: `crates/sap-cluster/src/placement.rs`
- Test: `crates/sap-cluster/src/placement.rs`, `crates/sap-cluster/src/session.rs`
- Modify: `crates/sap-cluster/tests/iroh_local.rs` (placement expectations)

**Interfaces:**
- Consumes: `ClusterState::healthy_nodes`, `NodeAdvertisement::{loaded_models, hardware}`, `ModelRequirements`.
- Produces: `compute_placement(&ClusterState, u64, &BTreeMap<ModelKey, ModelRequirements>) -> PlacementPlan` places every requested model on the same primary node; removes load from scoring; prefers nodes already holding requested models.

- [ ] Write failing tests: two models colocated on one primary; load changes leave the plan unchanged and produce no local unload; joining node does not move a pipeline already held by an existing node; a pipeline that does not fit wholly is unplaced; session routing with computed two-model placement succeeds.
- [ ] Run `cargo test -p sap-cluster` and confirm the new tests fail for the expected reasons.
- [ ] Implement atomic pipeline grouping, aggregate host/GPU capacity filtering, loaded-model preference, and deterministic node-id tie-break without load.
- [ ] Update existing placement tests that asserted spreading/unloading on join.
- [ ] Run `cargo test -p sap-cluster` and confirm all pass.

### Task 2: Drain before leaving the mesh

**Files:**
- Modify: `crates/sap-cluster/src/runtime.rs`
- Modify: `crates/sap-cluster/tests/iroh_local.rs`
- Modify: `services/sap/src/main.rs`

**Interfaces:**
- Produces: `submit_desired` keeps current loaded models as desired while local advertisement is draining; `drain_and_leave` in `services/sap/src/main.rs` advertises draining through `ClusterHandle::update_local`, waits for drain tasks, then calls `ClusterHandle::shutdown`.

- [ ] Write failing local iroh test: a node holding the pipeline sets draining, peer sees draining and loads the pipeline, drained node keeps its loaded models until `shutdown()`, and session routing moves to the peer.
- [ ] Run the new test and confirm it fails because the draining node unloads its models.
- [ ] Pin desired models to loaded models while draining.
- [ ] Change server shutdown to advertise draining before waiting for drain tasks and call `handle.shutdown()` only after drain tasks complete or the hard deadline is reached.
- [ ] Add a local iroh test proving cluster presence remains until drain tasks finish.
- [ ] Run `cargo test -p sap-cluster` and the relevant `sap-server` tests/checks.

### Task 3: Route live session stream requests through ownership

**Files:**
- Modify: `services/sap/src/recording_stream.rs`
- Modify: `services/sap/src/conversations.rs`
- Test: `crates/sap-cluster/src/session.rs` (routing behavior), existing server tests/checks.

**Interfaces:**
- Consumes: `crate::session::route_cluster_session(&AppState, SessionId)`.
- Produces: live server-draft recording streams and conversation streams call the same ownership route check as session streams before upgrading.

- [ ] Add session routing test coverage for colocated two-model placement and sticky owner across load changes (covered in Task 1/session tests).
- [ ] Add `route_cluster_session` calls to live server-draft recording streams and conversation streams.
- [ ] Run formatting, tests, and clippy for touched packages.

### Task 4: Documentation and discovery note

**Files:**
- Modify: `docs/clustering.md`
- Create: `docs/discoveries/2026-12-29-issue-153-mesh-bugs-step1.md`

- [ ] Update clustering docs for colocated pipeline placement, no load-based moves, drain-before-leave, and stream ownership routing.
- [ ] Record non-obvious findings and remaining limitations in a new discovery file.
- [ ] Commit atomically and open PR with `Refs #153`.
