# Identity and Resource Authorization Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement task-by-task. Steps use `- [ ]` checkboxes.

**Goal:** Every SAP resource has a tenant and app owner, and every HTTP, WebSocket, worker, and internal-service caller is identified and limited to operations it is allowed to perform.

**Architecture:** Credentials resolve to an immutable caller in the server layer. Authorization checks explicit actions against that caller. Store methods require a `ResourceOwner` and include it in every read, write, and list; workers obtain ownership from claimed work. Global principals cannot use app operations. This plan deliberately does not add end-user grants or quota accounting.

**Tech Stack:** Rust, Axum, SQLx/Postgres, tokio-tungstenite, jsonwebtoken, existing `sap-store` and `sap-server` crates.

**Spec:** `docs/superpowers/specs/2026-12-23-auth-and-quotas-design.md`

## Global Constraints

- Greenfield schema changes are direct; no backfills, default tenants, or legacy authentication mode.
- `unsafe_code = "deny"`; run clippy with `-D warnings` for touched packages.
- Raw credentials, bearer headers, and object keys are never logged or returned after creation.
- Every `/v1/*` route except `/health` passes through authentication.
- Resource queries include tenant and app ownership; cross-scope lookups return not found.
- `SAP_AUTH_MODE=disabled` requires an explicit flag and loopback bind.

## Review Focus

- An API key from app B in app A's tenant requests an A resource ID: it must behave as missing.
- A valid member key without the action scope calls a route: it must return `403`, not `401`.
- A sysadmin key calls a normal resource route: it must not gain an app owner by implication.
- A WebSocket handshake without a valid credential must never upgrade.
- A worker completes work after another worker took the lease: it must not write using the stale claim.

## Tasks

### Task 1: Identity schema and credential store

**Files:** create `crates/sap-domain/src/identity.rs`, `crates/sap-store/migrations/0012_identity_and_ownership.sql`, `crates/sap-store/src/auth.rs`; modify `crates/sap-domain/src/lib.rs`, `crates/sap-store/src/lib.rs`.

**Interfaces:** `TenantId`, `AppId`, `PrincipalId`, `ApiKeyId`, `ResourceOwner { tenant_id, app_id }`; `Store::create_tenant`, `create_app`, `create_global_principal`, `create_api_key`, `authenticate_api_key`, `revoke_api_key`, `app_principal`, `create_oidc_identity`, `authenticate_oidc_subject`, `allow_destination`, `destination_allowed`, `audit`, `ensure_local_owner`.

- [ ] Add tables for tenants, apps, principals, API keys, OIDC mappings, app destinations, and admin audit. Add non-null owner columns to every durable resource and change speaker uniqueness to `(app_id, external_id)`.
- [ ] Test that a revoked or expired key fails authentication and that an active key returns its app ownership and scopes.
- [ ] Test that an external speaker id can be reused by another app but not twice in one app.
- [ ] Run `TEST_DATABASE_URL=... cargo test -p sap-store auth`.

### Task 2: Credential primitives and request caller

**Files:** create `services/sap/src/auth.rs`; modify `services/sap/src/lib.rs`, `services/sap/src/api.rs`.

**Interfaces:** `auth::generate_api_key(prefix)`, `hash_credential(&str)`, `AuthService::authenticate(Option<&str>)`, `Role`, `Action`, `Caller::require(Action)`, `Caller::owner()`, `AuthCaller` extractor.

- [ ] Test that generated credentials contain at least 256 random bits and that hashing is deterministic and does not retain the raw value.
- [ ] Test the role/scope matrix: sysadmin passes admin only through explicit admin checks, viewer passes read actions only, member passes only granted scopes.
- [ ] Add an authentication middleware that inserts `Caller` and returns `401` with `WWW-Authenticate: Bearer` for missing or invalid credentials.
- [ ] Add tests for missing, malformed, revoked, and valid keys.

### Task 3: Scope repository operations to owners

**Files:** modify `crates/sap-store/src/lib.rs`, `crates/sap-store/src/recordings.rs`, and every handler under `services/sap/src/`.

**Interfaces:** every app-facing store method takes `owner: ResourceOwner`; worker claim carries `resource_owner`; handlers obtain it through `caller.owner()?`.

- [ ] Add ownership filters to audio, jobs, sessions, chunks, drafts, recordings, events, conversations, turns, TTS requests, speakers, and samples. Inserts derive owner from the passed scope or the parent row.
- [ ] Add database tests where app B tries get, update, list, delete, and child insertion against app A IDs and receives no object or not-found.
- [ ] Update every handler to extract `AuthCaller`, check its operation `Action`, use the caller's owner, and check destination allow-list membership.
- [ ] Test representative routes from each resource family for `401`, missing scope `403`, valid access, and cross-app not-found.

### Task 4: Bootstrap and audited administration

**Files:** create `services/sap/src/admin.rs`; modify `services/sap/src/main.rs`, `services/sap/src/api.rs`, `services/sap/src/config.rs`.

**Interfaces:** CLI `sap bootstrap-sysadmin`; admin endpoints `POST /v1/admin/tenants`, `POST /v1/admin/apps`, `POST /v1/admin/apps/:app_id/keys`, `DELETE /v1/admin/keys/:id`, `POST /v1/admin/apps/:app_id/destinations`, `POST /v1/admin/oidc-identities`.

- [ ] Bootstrap writes a sysadmin principal and one hashed key, prints the key once, and refuses to run without an explicit one-time confirmation value.
- [ ] Each admin mutation requires `Action::Admin`, validates input, writes `admin_audit` with actor and non-secret details, and returns secrets only in the creation response.
- [ ] Test that app keys cannot call admin routes and that audit records omit key material.

### Task 5: Destination and object authorization

**Files:** modify upload and streaming handlers in `services/sap/src/api.rs`, `session.rs`, `recordings.rs`, `snippets.rs`, `audio-store` call sites.

- [ ] Reject a configured destination that is not on the app allow-list before reading the request body.
- [ ] Fetch and authorize resource metadata before resolving an object key or starting an object-store read or write.
- [ ] Test a valid key requesting an unlisted configured destination and a foreign object id.

### Task 6: OIDC verification

**Files:** modify `services/sap/src/auth.rs`, `services/sap/src/config.rs`, `services/sap/Cargo.toml`; test `services/sap/tests/oidc.rs`.

**Interfaces:** `OidcVerifier::verify(token) -> Result<(issuer, subject), AuthError>` called by `AuthService` when the bearer token is not an API key.

- [ ] Require configured issuer, audience, JWKS URI, allowed algorithms, and cache TTL. Verify signature, issuer, audience, expiry, and not-before with bounded clock skew.
- [ ] Cache JWKS and refresh once on an unknown key id with a minimum refresh interval. Fail closed on refresh failure.
- [ ] Resolve `(issuer, subject)` to an enabled stored mapping after verification; never synthesize a principal from claims.
- [ ] Test valid, wrong audience, wrong issuer, expired, unknown subject, disabled mapping, and rotated key.

### Task 7: WebSocket and internal boundaries

**Files:** modify stream handlers in `services/sap/src/session.rs`, `recordings.rs`, `conversations.rs`, worker entry points, and model HTTP clients.

- [ ] Authenticate WebSocket upgrades before upgrade using headers for this plan. Reject query-string credentials. Plan 2 replaces this with one-use tickets for browser clients.
- [ ] Require a worker credential at worker startup and verify it against a service principal. Claiming returns ownership; worker operations use the claim owner and fencing token.
- [ ] Require a configured internal service token on SAP-to-model calls and reject missing credentials in model services when enabled.
- [ ] Test that an unauthenticated upgrade does not upgrade, a worker cannot write after losing its lease, and speaker matching only reads the claim's app speakers.

### Task 8: Verification and handoff

- [ ] Run `cargo fmt` for touched packages, `cargo test -p sap-domain`, store tests with `TEST_DATABASE_URL`, server tests with `TEST_DATABASE_URL`, and clippy `-D warnings`.
- [ ] Record decisions and failures in a new file under `docs/discoveries/`.
- [ ] Commit in task-sized commits and push the branch.
