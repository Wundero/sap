# Rolling Correction Audio Cache Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make rolling correction read and decode only the audio covering each window (plus padding), using a live-decoded 16 kHz PCM cache under the session destination.

**Architecture:** The live track writes each decoded PCM batch it successfully publishes as a contiguous sample-range object/row in `session_audio_cache` (same destination and `sessions/{id}/cache/...` prefix). Correction reads only cache rows whose sample range overlaps the window plus 2 s padding, verifies contiguity, and slices the exact window; if cache is absent/gapped it falls back to the existing full decode for correctness. Cache rows cascade with the session, count against stored-bytes quotas, and their object keys are returned for deletion with recordings/sessions and retention pruning.

**Tech Stack:** Rust, Tokio, SQLx/Postgres, Axum WebSocket live sessions, `sap-audio-store` destinations.

**Spec:** GitHub issue #173 (and #147 scheduling context).

## Global Constraints

- No cloud or bulk data access in tests; use local Postgres and `LocalAudioStore`.
- Derived audio is patient data: same session destination, quota accounting, retention and deletion.
- Corrected text and offsets must match the existing full-decode results for WebM/Opus and PCM.
- Tests must cover early/late byte equality, parity, deletion, reconnect/restart, and cache gaps falling back safely.

## Review Focus

- Cache gaps or partial writes: correction must fall back to the existing decode rather than returning shifted/garbled audio.
- Reconnect/restart after some cache segments already exist: the restored live track must not duplicate offsets or break correction coverage.
- Deleting a recording or pruning retention must remove cache objects as well as rows.
- Multi-track sessions (no per-track window identifier): fall back to existing full decode to preserve behavior.
- Windows outside available audio: clamp like the current implementation instead of reading past cached coverage.

---

### Task 1: Durable session audio cache storage and deletion

**Files:**
- Create: `crates/sap-store/migrations/0037_session_audio_cache.sql`
- Modify: `crates/sap-store/src/lib.rs` (`SessionAudioCacheSegment`, store methods, `delete_session`, recording deletion selection)
- Modify: `crates/sap-store/src/recordings.rs` (include cache keys in `RecordingDeletion`)
- Test: `services/sap/tests/rolling_correction.rs` (or store unit/integration test)

**Interfaces:**
- Produces: `Store::add_session_audio_cache_segment(owner, session_id, stream_id, channel_index, start_sample, end_sample, object_key, size_bytes) -> Result<bool, StoreError>`
- Produces: `Store::list_session_audio_cache(owner, session_id) -> Result<Vec<SessionAudioCacheSegment>, StoreError>`
- Produces: `Store::delete_session(owner, session_id) -> Result<Option<SessionDeletion>, StoreError>` returning destination + session/cache object keys.

- [ ] **Step 1: Write failing store/delete tests** asserting cache rows roundtrip, quota/user_ref trigger fills from session, deleting a recording returns cache keys, deleting a session returns cache/chunk keys, and `prune_finished_jobs` returns cache keys when pruning a completed recording.
- [ ] **Step 2: Run tests and confirm failure** (`TEST_DATABASE_URL=... cargo test -p sap-store` / target integration tests).
- [ ] **Step 3: Add migration with table, FK cascade, user_ref trigger, stored_bytes triggers; add store methods and deletion key collection.**
- [ ] **Step 4: Re-run tests and confirm pass.**
- [ ] **Step 5: Commit** (`feat(store): persist session audio cache with quota and deletion`).

### Task 2: Live track writes decoded PCM cache segments

**Files:**
- Modify: `services/sap/src/session.rs` (`LiveTrack`, `LiveSession`, `publish_track`)
- Test: `services/sap/tests/rolling_correction.rs` / `live_streaming.rs`

**Interfaces:**
- Consumes: Task 1 store methods and existing `AudioStore::put`.
- Produces: cache objects/rows written after successful live publication when rolling correction is enabled, only to session destination.

- [ ] **Step 1: Write failing live-path test** that streams WebM/Opus and PCM chunks with rolling correction enabled, drops/reconnects and restarts the server mid-session, and asserts contiguous cache rows cover decoded samples without duplicates.
- [ ] **Step 2: Run test to confirm failure.**
- [ ] **Step 3: Implement `TrackAudioCache` in live track; write `[processed_samples, end_samples)` before updating processed state, best-effort so live audio still works if cache fails.**
- [ ] **Step 4: Run test and confirm pass.**
- [ ] **Step 5: Commit** (`feat(live): cache decoded 16 kHz audio for rolling correction`).

### Task 3: Rolling correction reads only overlapping cache segments

**Files:**
- Modify: `services/sap/src/correction.rs`
- Test: `services/sap/tests/rolling_correction.rs`

**Interfaces:**
- Consumes: `Store::list_session_audio_cache`, `AudioStore::get`, live cache rows.
- Produces: correction window audio from cached segments overlapping `[start_ms*16 - padding, end_ms*16 + padding]`, exact slice `[start_ms*16, end_ms*16)`; falls back to `decode_session_chunks` when cache missing/gapped/multi-track.

- [ ] **Step 1: Write failing tests** using a counting `AudioStore`:
  - early vs late window in a long session read about equal bytes and only cache keys, far less than total;
  - cached correction WAV matches old full-decode WAV and resulting correction events/times for WebM/Opus and PCM;
  - missing/gapped cache falls back correctly;
  - correction worker restart (new handler) processes pending window from persisted cache;
  - cache deletion via recording delete/retention removes objects.
- [ ] **Step 2: Run tests and confirm failure.**
- [ ] **Step 3: Implement cache selection/contiguity check/padding/slicing and fallback in `process_window`; keep old decoder helper for fallback.**
- [ ] **Step 4: Run package tests/fmt/clippy and confirm pass.**
- [ ] **Step 5: Commit** (`fix(correction): read only cached window audio per window`).

### Task 4: Discovery notes and manual measurement instructions

**Files:**
- Create: `docs/discoveries/2026-12-30-issue-173-correction-cache.md`

- [ ] **Step 1: Record design, deletion/quota behavior, tests, and manual 3-hour measurement procedure (not run here).**
- [ ] **Step 2: Run touched-package fmt/check/test/clippy, commit, push, open PR against `issue/147-scheduling` with `Refs #173`.**
