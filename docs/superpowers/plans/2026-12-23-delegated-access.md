# Delegated Resource Access Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans task-by-task.

**Goal:** An app can give a browser or device access to one SAP resource without exposing its API key or proxying the user's traffic.

**Architecture:** SAP issues opaque grants at app request. Grants inherit the resource's tenant and app, carry an app-local user reference and narrowed role/scopes, and authorize only that resource. Browser WebSockets use single-use tickets exchanged for a connection whose lifetime is bounded by the grant.

**Tech Stack:** Existing Rust/Axum/SQLx server, TypeScript SDK packages.

**Spec:** `docs/superpowers/specs/2026-12-23-auth-and-quotas-design.md`

## Global Constraints

- Grants and tickets are random 256-bit values, stored only as hashes, and returned once.
- Re-minting never changes the user or resource binding of an existing grant.
- A grant from app B cannot mint, read, or revoke access to an app A resource.
- No long-lived credential appears in a URL or WebSocket query string.

## Review Focus

- Re-minting after the user's role changed in the app must permit the app to choose narrower access without revoking unrelated devices.
- A ticket used twice concurrently must result in one connection only.
- A connection whose grant expires must close even if the client keeps sending audio.
- The SDK refreshing a grant mid-recording must resume uploads without duplicating acknowledged chunks.

## Tasks

### Task 1: Grant and ticket persistence

**Files:** create `crates/sap-store/migrations/0013_resource_grants.sql`, `crates/sap-store/src/grants.rs`.

**Interfaces:** `ResourceGrantRecord`, `IssueGrant`, `GrantScope`; `Store::issue_grant`, `authenticate_grant`, `revoke_grant`, `revoke_resource_grants`, `issue_live_ticket`, `consume_live_ticket`; `Caller` gains grant identity and bound resource.

- [ ] Add grants with tenant, app, user reference, resource kind/id, role, scopes, expiry, revocation, and creation metadata. Add tickets with grant, resource, operation, optional origin, expiry, consumed time, and hash.
- [ ] Test expiry and revocation. Test that a ticket consumed in one transaction cannot be consumed by a concurrent transaction.
- [ ] Update authentication to resolve grants only for resources matching tenant, app, and kind.

### Task 2: App management operations

**Files:** modify handlers and add `/v1/recordings/:id/grants`, `/v1/grants/:id` revoke, and equivalent resource endpoints through a shared router.

- [ ] A resource creation request may include a user reference, role, and scopes; create the resource and grant in one transaction and return the credential once.
- [ ] Re-mint requires an app key for the owning app, checks that the user reference matches the existing binding when renewing, and stores the chosen replacement permissions. Normal issue can create a new grant for another user only with an explicit role that allows sharing.
- [ ] Revocation can target one grant or all grants for a resource. Older grants remain active until revoked or expired.
- [ ] Test that a grant cannot be widened, moved to another resource, or used on app-management routes.

### Task 3: Resource-grant authorization on every direct-user operation

**Files:** modify domain action checks and handlers for recordings, sessions, conversations, TTS, and snippets.

- [ ] Check resource binding before resource lookup and apply both grant scopes and the app/tenant ownership.
- [ ] Define and test a permission table for each resource kind. Grants can read/write their resource but cannot delete it unless the app explicitly included deletion.
- [ ] Test cross-resource and cross-app attempts for each resource family.

### Task 4: Live tickets and connection lifetime

**Files:** modify `services/sap/src/recordings.rs`, `recording_stream.rs`, `session.rs`, `conversations.rs`; add ticket route.

- [ ] `POST /v1/live-tickets` accepts the target resource and operation, requires a valid grant, checks origin against the app's allowed origins, and returns a ticket.
- [ ] The upgrade consumes the ticket before starting the stream. Bind connection identity to grant id, resource, operation, and origin.
- [ ] Cap the connection at the earlier of grant expiry and a configured maximum. On expiry close with a stable close code; the client reconnects with a fresh ticket.
- [ ] Test rejected origins, wrong resource, expired and replayed tickets, connection beyond grant expiry, and reconnect with a re-minted grant.

### Task 5: Client SDK refresh flow

**Files:** modify `packages/sap-client-sdk/src/recordings.ts`, `primary-path.ts`, `delivery.ts`, `index.ts`, `packages/sap-client-sdk-react`; add tests.

- [ ] Replace query-string access tokens with a ticket callback supplied by the host app.
- [ ] Give the host one callback to request a new recording grant from its backend; the SDK calls it on `401` and close code for expiry, bounded to one concurrent refresh.
- [ ] Reconnect using the existing idempotent chunk sequence model so retries do not duplicate audio. Surface permanent revocation separately from expiry.
- [ ] Add unit tests for one refresh under concurrent failures, permanent revocation, and reconnect after grant refresh.

### Task 6: Verification

- [ ] Run Rust store/server tests, SDK unit tests and browser tests, formatting, and clippy.
- [ ] Update API docs and the flow example for app backend + SDK.
- [ ] Record findings and commit.
