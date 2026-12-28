# Recordings API and SDK Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ship a consistent recordings API, reliable resumable uploads, durable transcript updates, on-device transcription registry, and vanilla/React SDK foundation.

**Architecture:** Recordings are a server resource layered over durable sessions/audio/jobs/transcripts. One validated chunk/store path serves WebSocket and HTTP uploads. One recording stream carries upload and observation events. The vanilla SDK owns controllers; React only subscribes.

**Tech Stack:** Rust/Axum/SQLx/Postgres, TypeScript/WebSocket/OPFS/IndexedDB, React 19.

**Spec:** `docs/superpowers/specs/2026-12-23-recordings-sdk-design.md`

## Global Constraints

- Postgres is the only authoritative datastore; audio bytes stay in configured destinations.
- Never make client drafts final transcripts or agent input.
- Do not treat a chunk as acknowledged before durable server storage.
- Keep final-transcript revision history; provisional updates are current display only.
- Local transcription is opt-in, lazy, and falls back automatically to server live transcription.
- Server model downloads verify checksums and cache locally.

## Tasks

### Task 1: Server recording schema and validation primitives

**Files:** `crates/sap-domain/src/recording.rs`, `crates/sap-store/migrations/0010_recordings.sql`, `crates/sap-store/src/lib.rs`, `crates/sap-domain/src/lib.rs`.

- Add recording id, source, status, part, event, draft update, and upload progress types.
- Add integer/millisecond validation for sequence numbers, sizes, and revisions.
- Add recording/session links, chunk checksums, recording events, draft ids/revisions, and recording indexes.
- Test status derivation, draft revision monotonicity, and checksum mismatch rejection.

### Task 2: Server upload protocol and HTTP fallback

**Files:** `services/sap/src/upload.rs`, `services/sap/src/session.rs`, `services/sap/src/api.rs`.

- Define one chunk parser: 16-byte fields + 32-byte SHA-256 + payload.
- Validate checksum, sequential sequence, duplicate equivalence, and session-open state.
- Store chunks, return watermark/bytes acknowledgements and resumable progress snapshots.
- Add HTTP `POST /v1/recordings/{id}/chunks` using the same handler.
- Test duplicate ack, conflicting duplicate rejection, gap rejection, bad checksum, resume snapshot.

### Task 3: Recordings API and events

**Files:** `services/sap/src/recordings.rs`, `services/sap/src/api.rs`, `services/sap/src/worker.rs`, `crates/sap-store/src/lib.rs`.

- Implement create/list/get/delete/audio/transcript/revisions/retry endpoints.
- Make session creation create a linked recording and session stream delegate to recording stream.
- Add durable events for status and transcript changes; `GET /events?after=`.
- Verify final checksum/size during assembly and emit failure.
- Test recording lifecycle, pagination, delete idempotency, provisional replacement vs final history, audio range read, retry.

### Task 4: Draft updates and final hints

**Files:** `services/sap/src/session.rs`, `services/sap/src/worker.rs`, `crates/sap-store/src/lib.rs`, `crates/sap-processing/src/lib.rs`.

- Accept `draft_id`, `revision`; upsert only newer revisions; validate committed range.
- Add session/recording policy `draft_hints` default off.
- In final worker, collect draft hints only when enabled, bound/sanitise them, pass only to model adapters that accept hints, and record whether hints were applied.
- Test stale draft revision ignored, committed-range enforcement, hint disabled by default, hint failure never fails final.

### Task 5: Server model proxy

**Files:** `services/sap/src/models.rs`, `services/sap/src/config.rs`, `services/sap/src/api.rs`.

- Add manifest with id, files, URLs, SHA-256, content type, and size.
- Download to cache atomically, verify SHA-256, and reject mismatches.
- Serve manifest and cached bytes with range/ETag support; bound concurrent downloads.
- Test cache hit, checksum mismatch, range response, no path traversal.

### Task 6: Vanilla SDK transport, framing, and recordings client

**Files:** `packages/sap-client-sdk/src/*`.

- Replace stale framing with checksummed recording frames and tests against server layout.
- Add credential-provider seam and configurable base URL/WebSocket URL.
- Add recordings controllers: create/list/get, upload with durable queue, resume from snapshot, ack processing, fallback HTTP, events/reconnect, transcript/draft subscriptions, audio retrieval, delete/retry.
- Keep `ReliableAudioRecorder` as capture feeding the recording upload controller.
- Test offline queue, resume after reconnect, duplicate ack, HTTP fallback, stale transcript event ignored.

### Task 7: Local transcription core and registry

**Files:** `packages/sap-client-sdk/src/local/*`.

- Add PCM normalisation/timing utilities and custom provider interfaces (segment callback, media recorder, readable PCM stream).
- Add registry/selection for Whistle, Moonshine Tiny/Small, Parakeet, language detection, profiles, capability checks.
- Add lazy adapter loading, unload, error fallback to server live, and committed-range draft submission.
- Add server model proxy/direct asset URL configuration.
- Test selection table, unknown-language stays Whistle, fallback path, draft commit gating, provider adapters with fakes.

### Task 8: React bindings and docs

**Files:** `packages/sap-client-sdk-react/*`, docs updates, a new file under `docs/discoveries/`.

- Add provider and `useRecording`/`useRecordings` via `useSyncExternalStore`; no duplicated logic.
- Add package build/test/typecheck scripts and workspace integration.
- Update `docs/sdk-gaps.md`, `docs/sessions.md`, `docs/transcripts.md`, `docs/auth-and-quotas.md` status notes.
- Run SDK tests, typecheck, browser tests where available; run touched Rust tests/clippy.
