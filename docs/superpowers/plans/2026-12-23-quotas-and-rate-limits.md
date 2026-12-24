# Quotas and Rate Limits Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans task-by-task.

**Goal:** Expensive work cannot start without durable capacity at every applicable scope, and completion, failure, retry, crash, and deletion leave accurate accounting.

**Architecture:** Policies set limits. Reservations join the transaction that creates work or accepts an input increment. Workers extend reservations before expensive steps and commit actual amounts once. The ledger is authoritative and counters are derived. Rate limits use separate durable token buckets.

**Tech Stack:** Postgres transactions, existing Rust store/API/worker/storage boundaries.

**Spec:** `docs/superpowers/specs/2026-12-23-auth-and-quotas-design.md`

## Global Constraints

- Usage and quota decisions are durable in Postgres and correct across API and worker instances.
- Failed or cancelled work does not charge. Retry never doubles a charge.
- A ceiling is reserved before unknown-cost work; actual cost replaces it only at successful completion.
- Enforcement never deletes accepted user data.
- Quota operations never expose another tenant's limits or usage.

## Review Focus

- Two simultaneous requests at the last allowed unit: exactly one reserves.
- A worker crashes after reserving but before processing: expiry releases capacity without charging.
- Actual audio duration is longer than the estimate: processing stops before overrunning or extends within policy.
- A storage object delete and upload race while stored-bytes quota is at the limit: accounting stays consistent.
- A rate-limit bucket at a window boundary does not admit an unbounded burst.

## Tasks

### Task 1: Policy, usage, and reservation schema

**Files:** create `crates/sap-store/migrations/0014_quotas.sql`, `crates/sap-store/src/quotas.rs`, `crates/sap-domain/src/quota.rs`.

**Interfaces:** `Dimension`, `Window`, `Limit`, `QuotaScope { tenant, optional app, optional user }`, `ReservationId`, `ReserveRequest`; `Store::set_policy`, `list_effective_limits`, `reserve`, `extend_reservation`, `release_reservation`, `commit_usage`.

- [ ] Add policies, windowed usage counters, current gauges, reservations, and append-only usage events. Window starts are UTC calendar month or a singleton window for gauges/concurrency.
- [ ] `reserve` locks applicable scope rows in deterministic order, checks every limit, writes reservations for each scope, and records an idempotency key.
- [ ] Test two concurrent reservations against one remaining unit, unlimited sentinel, lower-level limit tighter than tenant, and deterministic ordering without deadlock.
- [ ] Test idempotent retry of the same reservation request and commit-once behavior.

### Task 2: Creation and API enforcement

**Files:** modify resource services in `services/sap/src/` for uploads, jobs, live sessions, recordings, conversations, turns, and TTS.

- [ ] Reserve estimated size/cost before creating the resource in the same transaction. Link the resource and operation id to the reservation.
- [ ] Preflight all dimensions and return `403` for permanent denial or `429` with `Retry-After`, `quota_exceeded`, dimension, and retry time for exhaustion.
- [ ] Uploads reserve the declared ceiling and commit accepted bytes as they are stored. Streaming reservations extend in bounded increments before accepting a chunk.
- [ ] Test rejection leaves no resource or audio bytes, successful creation has one active reservation, and parallel requests cannot exceed the limit.

### Task 3: Worker confirmation and settlement

**Files:** modify `services/sap/src/worker.rs`, `crates/sap-worker/src/lib.rs`, processing startup.

- [ ] Worker renews the reservation with the job lease. Before decode/ASR/LLM/TTS work, decode or estimate actual cost, extend within policy, and fail with a quota failure if not possible.
- [ ] On successful work commit actual amounts once and release excess. On failure, cancellation, or final lease expiry release unused reservation.
- [ ] A retry uses the same reservation id. Test worker crash, retry after partial work, actual greater than estimate, actual less than estimate, and cancellation race.

### Task 4: Storage and connection gauges

**Files:** modify upload, finalization, snippet, delete, and retention paths; recording/conversation stream lifecycle.

- [ ] Stored bytes reserve before writing, convert to current usage when retained, and decrement on deletion or lifecycle expiry. Count one logical object once and include assembly outputs.
- [ ] Count open WebSocket connections by tenant, app, and user and release on every disconnect path.
- [ ] Test finalization failure, repeated delete, retention expiry, and connection cleanup after crash/reconnect grace expiry.

### Task 5: Rate limits

**Files:** create `crates/sap-store/src/rate_limits.rs`, `services/sap/src/rate_limit.rs`; add schema with quotas migration.

**Interfaces:** `RateLimitRule`, `RateLimitKey`, `Store::take_rate_token`, `RateLimitDecision { allowed, retry_at }`.

- [ ] Implement durable atomic token buckets keyed by operation and tenant/app/user. Apply rules at API middleware or operation start, without consuming quota.
- [ ] Limit failed authentication by hashed source and credential id with exponential delay. Do not allow one source to lock out an unrelated key.
- [ ] Return stable `rate_limited` responses. Add WebSocket chunk/message limits with close code.
- [ ] Test concurrent consumption at the boundary, refill timing, retry header, and that failed auth attempts do not reveal tenant state.

### Task 6: Reconciliation and administration

**Files:** modify worker background tasks and admin API.

- [ ] Periodically expire reservations whose lease and extending operation are gone; recompute counters from the ledger and record mismatches before repairing.
- [ ] Admin routes create and change policies. Account in observe mode first, recording would-be denials; enforcement is a separate audited switch.
- [ ] Metrics include current reservations, denials by dimension, over-limit gauges, and reconciliation corrections without tenant secrets.
- [ ] Test crash expiry, stale lease, ledger rebuild, observe mode, and switching to enforcement while already over limit.

### Task 7: Verification and rollout notes

- [ ] Run store, server, worker, processing, and audio-store test suites with required infrastructure, formatting, and clippy.
- [ ] Run a concurrent boundary-load test against Postgres and verify no oversubscription.
- [ ] Update operator documentation for windows, observation, enforcement, and reconciliation.
- [ ] Record findings and commit.
