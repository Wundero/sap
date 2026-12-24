# Idempotent Mutations Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [x]`) syntax for tracking.

**Goal:** Make JSON mutations safe to retry by committing an app/operation-scoped key claim and response with the operation itself.

**Architecture:** A Postgres row holds the key, request fingerprint, and serialized response. The operation runs inside the transaction that inserts the claim, so a crash leaves neither work nor a claim. Concurrent requests block on the unique key and then replay the committed response. Server handlers opt in by reading the header and giving the store a closure that uses the supplied transaction.

**Tech Stack:** Rust, Axum, SQLx, Postgres, SHA-256.

**Spec:** `docs/superpowers/specs/2026-12-23-server-sdk-design.md`

## Global Constraints

- Keys are scoped to app and operation, retained for 24 hours, and never derived from request content.
- Reusing a key with different bytes is a conflict. Replays preserve status and exact body bytes.
- Operations without a key retain their current transaction behavior.
- Postgres is authoritative; no Redis or process-local idempotency state.

## Review Focus

- A failed operation must not leave a completed or pending key.
- Two concurrent requests with one key must create one resource; neither may create duplicates.
- Expired keys must allow later reuse without violating the primary key.
- A caller must not replay another app's response by choosing the same key.

### Task 1: Durable idempotency store

**Files:**
- Create: `crates/sap-store/migrations/0022_idempotency.sql`
- Create: `crates/sap-store/src/idempotency.rs`
- Modify: `crates/sap-store/src/lib.rs`
- Test: `services/sap/tests/idempotency.rs`

**Interfaces:**
- Produces `Store::idempotent(owner, operation, key, fingerprint, run)`, where `run(&mut Transaction)` returns the response status and bytes. Returns `IdempotentResponse { status, body, replayed }`.

- [x] Add the table and store method.
- [x] Add a test proving replay, conflict, app isolation, concurrency, and expiry.
- [x] Run the Postgres-backed tests.

### Task 2: Idempotent job creation

**Files:**
- Create: `services/sap/src/idempotency.rs`
- Modify: `services/sap/src/api.rs`
- Modify: `crates/sap-store/src/lib.rs`

**Interfaces:**
- Produces `idempotency_key(&HeaderMap) -> Result<Option<String>, ApiError>` and `fingerprint(&[u8]) -> Vec<u8>`.
- Produces `Store::create_job_in_tx(&mut Transaction, owner, audio_id, policy, queue, priority)`.

- [x] Parse and validate the header; reject empty or overlong keys with 400.
- [x] Run job creation and response serialization in the idempotent transaction.
- [x] Test an HTTP replay and a mismatched body.
- [x] Format, lint, test touched packages, commit, and push.
