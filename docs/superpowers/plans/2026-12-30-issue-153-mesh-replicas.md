# Issue 153 Step 2: Model Replicas and Free-Slot Routing Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [x]`) syntax for tracking.

**Goal:** Let each model have stable min/max replicas (including all capable nodes for live models), spread replicas across known zones, advertise free slots per model and work kind, and route work by two random suitable nodes with receiver refusal and retry while keeping live sessions pinned until drain/fail.

**Architecture:** Extend `NodeAdvertisement`/`ModelRequirements` with replica policy, zone, and free-slot maps; rework `compute_placement` around stable pipeline replica units and zone-aware selection; add `routing.rs` with two-choice free-slot selection, receiver-refusal retry, and a `CapacityTracker`; adapt `SessionRouter` to pin on the same routing order; expose config in `services/sap`.

**Tech Stack:** Rust 2024, serde, sha2, tokio, existing iroh gossip runtime.

**Spec:** GitHub issue #153 (step 2 only), plus `docs/clustering.md` and `docs/discoveries/2026-12-29-issue-153-mesh-bugs-step1.md`.

## Global Constraints

- Work only in `/home/sam/repos/sap/worktrees/issue/153-mesh-replicas`, branch `issue/153-mesh-replicas`.
- Do not depend on `issue/147-scheduling`; define compatible `WorkKind` values in `sap-cluster`.
- Do not implement remote model execution, DNS auto-join, or any-gateway forwarding.
- Until step 3, all pipeline models stay colocated on each replica node.
- Preserve step 1 behavior: stable placement ignores load, draining keeps loaded models, mixed pipeline versions refused.
- `unsafe_code = deny`; clippy `-D warnings` on touched packages; format touched packages.

## Review Focus

- Missing free-slot entries from older nodes must not make all routing fail; treat absent as 0 capacity for comparison but still a candidate.
- A draining node must not appear as a placement/session target while retaining its loaded models.
- Load-before-unload must not deadlock model replacement when a node loses fit; deferred unload must wake when the replacement loads.
- All-capable replication must include every capable healthy host, including mixed hardware that only some nodes fit.
- Conflicting per-model min/max in one colocated pipeline must converge deterministically without violating minimums.

---

### Task 1: Replica policy, zones, and stable placement

**Files:**
- Modify: `crates/sap-cluster/src/state.rs`
- Modify: `crates/sap-cluster/src/placement.rs`
- Modify: `crates/sap-cluster/src/lib.rs`
- Test: unit tests in `state.rs` and `placement.rs`

**Interfaces:**
- Consumes: existing `ClusterState`, `NodeAdvertisement`, `ModelRequirements`, `PlacementPlan`.
- Produces: `ReplicaCount::{Fixed(u32), AllCapable}`, `ModelPolicy { min_copies: u32, max_copies: ReplicaCount }`, `ModelRequirements.policy`, `NodeAdvertisement.zone: Option<String>`, `Placement.nodes` = active replica hosts, `compute_placement` zone-spread stable replicas, `rebalance_for_local` load-before-unload.

- [x] Add failing tests for: default single replica, min/max replicas, all-capable live model, zone spread, stable across load/join, drain/leave replacement, fit-loss load-before-unload.
- [x] Implement policy types and merge semantics; update literals and placement algorithm.
- [x] Run `cargo test -p sap-cluster`; commit.

### Task 2: Free slots, two-choice routing, refusal retry, live pinning

**Files:**
- Create: `crates/sap-cluster/src/capacity.rs`
- Create: `crates/sap-cluster/src/routing.rs`
- Modify: `crates/sap-cluster/src/session.rs`
- Modify: `crates/sap-cluster/src/error.rs`
- Modify: `crates/sap-cluster/src/runtime.rs`
- Modify: `crates/sap-cluster/src/lib.rs`
- Test: unit tests in `capacity.rs`, `routing.rs`, `session.rs`

**Interfaces:**
- Consumes: Task 1 placement/state types.
- Produces: `WorkKind::{Live, Correction, Recording, LiveFinal}`, `FreeCapacity`, `NodeAdvertisement.free_slots`, `LocalUpdate.free_slots`, `CapacityTracker::{new, free_slots, try_acquire}`, `CapacityLease`, `route_work`, `route_and_try`, `ClusterError::{NodeFull, AllNodesFull}`, `SessionRouter::route_trying`, pinned `route`.

- [x] Add failing tests for: two-choice picks higher free slot, receiver full refusal retries next, all full errors, capacity tracker lease release, live pin unchanged by load, drain failover, route_trying refusal.
- [x] Implement capacity tracker, router, session/runtime/error wiring.
- [x] Run `cargo test -p sap-cluster`; commit.

### Task 3: Server configuration and runtime wiring

**Files:**
- Modify: `services/sap/src/config.rs`
- Modify: `services/sap/src/cluster.rs`
- Modify: `crates/sap-cluster/src/runtime.rs`
- Test: config tests in `services/sap/src/config.rs`, cluster tests in `services/sap/src/cluster.rs`

**Interfaces:**
- Consumes: Task 1 `ModelPolicy`/`ReplicaCount`, Task 2 `FreeCapacity`/`WorkKind`.
- Produces: `ClusterConfig.zone`, `ClusterConfig.model_copies: BTreeMap<String, ModelPolicy>`, `[cluster] zone`, `[cluster.model_copies]` parsing/validation, `SAP_CLUSTER_ZONE`, pipeline policy application in `start_with_host`, `ClusterOptions.zone/free_slots`.

- [x] Add failing config tests for zone and model_copies (fixed/all aliases/validation).
- [x] Implement config parsing and wire options; run server config tests; commit.

### Task 4: Deterministic multi-node simulation tests

**Files:**
- Create: `crates/sap-cluster/tests/mesh_simulation.rs`
- Modify: `crates/sap-cluster/tests/iroh_local.rs` if needed for multi-replica advertisement.

**Interfaces:**
- Consumes: all public Task 1-2 APIs.
- Produces: integration tests for full-node refusal/retry, replica spread/zone spread, drain/leave failover, live pinning, fit loss, load-before-unload, and 100-node placement/routing scale.

- [x] Add failing simulation tests, then adjust only if they reveal bugs.
- [x] Run `cargo test -p sap-cluster`; commit.

### Task 5: Documentation and verification

**Files:**
- Modify: `docs/clustering.md`, `docs/platform-configuration.md`
- Create: `docs/discoveries/2026-12-30-issue-153-mesh-replicas-step2.md`

- [x] Document replica policy, zones, free slots, two-choice routing, receiver refusal, pinned sessions, config keys, limitations for steps 3/4.
- [x] Run fmt/check/test/clippy for `sap-cluster` and `sap-server` (targeted tests); commit and open PR against `issue/153-mesh-bugs` with `Refs #153`.
