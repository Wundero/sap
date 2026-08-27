# Phase 14: Async Handoff & Retention

**Goal**: Let users submit a live session for accurate async processing. Implement submit-for-processing endpoint, auto-fire on close, and retention sweep for unclaimed sessions. Reuses the existing async pipeline's gateway ingestion contract.

**Dependencies**: Phase 12 (live-gateway session lifecycle, Redis state machine, WebSocket recording), Phase 03 (async pipeline gateway, q:preprocess, job record shape, GET /v1/transcriptions/{job_id} retrieval).

**Estimated time**: 5-7 hours

---

## Architecture Flow (this phase)

Live transcription is fast but inaccurate. After a live session, users can submit the full recording to the async pipeline for accurate processing. The handoff reuses the exact same ingestion contract as the async gateway — the live-gateway becomes a second entry point into the pipeline.

```
User's live session (WebSocket streaming):
    → live-gateway records raw audio to shared volume
      /data/audio/live/{session_id}/recording.raw
    → real-time diarization + transcription (fast, low accuracy)

User decides "this session matters":
    POST /v1/live-sessions/{session_id}/submit-for-processing
      (JSON body: webhook_url, escalation_width, keyterms,
       speaker_source, num_speakers, etc. — minus audio file)

    │
    ├── Session is CLOSED (recording complete)
    │       → read recording file from shared volume
    │       → create job record in Redis: job:{job_id}
    │       → enqueue q:preprocess with PreprocessMessage {
    │           job_id, audio_path: "/data/audio/live/{s_id}/recording.raw"
    │         }
    │       → return 202 { job_id, status: "queued_immediate" }
    │       → session stays closed, job_id stored on session
    │
    ├── Session is OPEN (still streaming)
    │       → pre-allocate job_id (UUID v4)
    │       → store job config in Redis under session key
    │       → transition session state → awaiting_close_and_process
    │       → return 202 { job_id, status: "queued_at_close" }
    │       → user can continue streaming
    │       → when session eventually closes → auto-fire (below)
    │
    └── Session is AWAITING_CLOSE_AND_PROCESS (already submitted)
            → return existing job_id + status (idempotent)

Auto-fire on session close:
    → last WebSocket disconnects → session transitions to closed
    → check: is session in awaiting_close_and_process?
    → YES: read stored job config from Redis
    → enqueue q:preprocess using pre-allocated job_id
    → log INFO: "session {id} auto-submitted, job {job_id}"
    → session state → submitted

Async pipeline takes over (Phase 03 contract):
    q:preprocess → preprocess-worker (VAD, SNR, segments)
    → fan-out: q:diarize + q:transcribe-primary
    → fan-in: q:align-merge → q:escalate-reconcile
    → q:speaker-label → q:finalize → pub/sub completion + webhook

Retrieval (existing, nothing new):
    GET /v1/transcriptions/{job_id} → 200 with TranscriptResult
    OR webhook POST to caller's webhook_url

Retention sweep (background, in live-gateway):
    every N seconds → query Redis for closed sessions
    where closed_at < now - unclaimed_session_ttl_seconds
    → delete recording file + Redis session state
    → state → expired
    → awaiting_close_and_process sessions NEVER expired
```

> **Distinction from progressive delivery (Phase 25 / addendum §3).** This phase's
> `submit-for-processing` is the *explicit, gated* handoff — the full recording goes to the async
> pipeline once, either immediately (closed) or auto-fired on close (`awaiting_close_and_process`).
> Phase 25 adds a **different mode**: when a session sets `progressive_offline_quality: true`,
> completed turns are submitted to the async pipeline *automatically and continuously* during the
> session — not gated behind `submit-for-processing`, not batched until close. The two are
> complementary, not alternatives: progressive delivery handles per-turn live correction while a
> session is open; this phase's whole-session job still runs and backs the webhook.
>
> **Per-turn vs whole-session diarization (addendum §4 — resolved).** The webhook result is always
> the full-session pipeline's output, so whole-session diarization/speaker-labeling context is
> authoritative, full stop. Per-turn `correction` events sent during an active session (Phase 25)
> may carry provisional, turn-only-context diarization that gets silently superseded once the
> whole-session pass finishes. This phase is the owner of the whole-session pass — it must not let
> any per-turn delivery become, even accidentally, the source of truth for the final result.
>
> **In-session incremental diarization state (addendum §5 — cross-ref).** Phase 25 maintains a
> cumulative per-cluster embedding set that accumulates across a session, so *this* phase's
> whole-session pass can consume accumulated evidence rather than clustering the entire session
> from zero. This phase should be written to accept such accumulated state when present (it's
> optional — sessions without Phase 25 still cluster from zero).

---

## Task Dependency Graph

```
T1 (submit-for-processing endpoint)
 │
 ├──> T2 (auto-fire on session close) — depends on T1 (needs stored job config)
 │
 ├──> T4 (integration with async pipeline) — depends on T1 (needs job_id + enqueue)
 │
T3 (retention sweep) — parallel to T1+T2 (independent of handoff logic)
 │
T5 (E2E live-to-async test) — depends on T1+T2+T3+T4 all done
```

T1, T3 are parallelizable.
T2 depends on T1 (needs the stored job config in Redis).
T4 depends on T1 (needs job creation + enqueue pattern).
T5 depends on everything.

---

## Detailed Tasks

### Task 1: submit-for-processing endpoint

- **WHERE**: `services/live-gateway/src/routes.rs` (extend), `services/live-gateway/src/handoff.rs` (NEW)
- **HOW** (TDD — write integration tests first):
  - New route: `POST /v1/live-sessions/{session_id}/submit-for-processing`
    - Authenticated via Bearer token (same sap-auth middleware as all live-gateway routes)
    - Accept JSON body matching async pipeline's `TranscriptionRequest` schema:
      ```json
      {
        "webhook_url": "https://example.com/webhook" | null,
        "escalation_width": 0 | 1 | 2 | ...,
        "keyterms": ["term1", "term2"] | null,
        "speaker_source": { "type": "in_cluster", ... } | null,
        "num_speakers": 3 | null,
        "language": "en" | null
      }
      ```
      Note: NO `audio` field — audio is the session recording file on shared volume.
    - Idempotent: calling twice returns same `job_id` + status. No duplicate jobs.

  - **State-dependent behavior** (in `handoff.rs`):

    | Session State | Behavior | Response |
    |---|---|---|
    | `closed` | Read recording file from shared volume. Create job record in Redis (`job:{job_id}`). Enqueue `q:preprocess` immediately. | 202 `{ "job_id": "<uuid>", "status": "queued_immediate" }` |
    | `open` | Pre-allocate `job_id` (UUID v4). Store job config in Redis under session key (`session:{id}:handoff`). Transition session to `awaiting_close_and_process`. | 202 `{ "job_id": "<uuid>", "status": "queued_at_close" }` |
    | `awaiting_close_and_process` | Return existing `job_id` from session state. No new job created. | 200 `{ "job_id": "<uuid>", "status": "queued_at_close" }` |
    | `submitted` | Return existing `job_id` from session state. | 200 `{ "job_id": "<uuid>", "status": "submitted" }` |
    | `expired` | Session gone. | 410 `{ "error": "session_expired" }` |
    | `not found` | Session never existed. | 404 `{ "error": "session_not_found" }` |

  - **`handoff.rs`** — `pub async fn handle_submit_for_processing(session_id: Uuid, request: TranscriptionRequest, redis: &RedisClient, shared_volume_path: &Path, state_machine: &SessionStateMachine) -> Result<HandoffResponse>`
    1. Look up session in Redis. If not found → 404.
    2. Read session state.
    3. Dispatch based on state (table above).
    4. For `closed` path:
       a. Generate `job_id` (UUID v4).
       b. Read recording from `{shared_volume_path}/live/{session_id}/recording.raw` — verify file exists (404 if not).
       c. Create job record in Redis hash `job:{job_id}` with fields:
          - `status = "pending"`
          - `source = "live_session"`
          - `session_id = {session_id}`
          - `webhook_url = <from request>`
          - `escalation_width = <from request>`
          - `keyterms = <JSON array>`
          - `speaker_source = <JSON>`
          - `created_at = <ISO 8601>`
       d. Enqueue `q:preprocess` with `PreprocessMessage { job_id, audio_path: "/data/audio/live/{session_id}/recording.raw" }`.
       e. Link job_id to session: `session:{id}:job_id = job_id`.
       f. Return 202.
    5. For `open` path:
       a. Pre-allocate `job_id` (UUID v4).
       b. Store job config in Redis: `session:{id}:handoff` = JSON of `StoredHandoffConfig { job_id, webhook_url, escalation_width, keyterms, speaker_source, num_speakers }`.
       c. Transition session to `awaiting_close_and_process` via state machine.
       d. Return 202.
    6. For `awaiting_close_and_process` path:
       a. Read pre-allocated `job_id` from `session:{id}:handoff`.
       b. Return 200 with existing `job_id`.
    7. For `submitted` path:
       a. Read `job_id` from `session:{id}:job_id`.
       b. Return 200 with existing `job_id`.
    8. For `expired` path: return 410.

  - **Redis key schema (new)**:
    - `session:{id}:handoff` → JSON of `StoredHandoffConfig` (exists only during `awaiting_close_and_process`)
    - `session:{id}:job_id` → UUID string (set after submission, persists for retrieval)

  - **Tests** (in `services/live-gateway/tests/handoff.rs` or inline in `handoff.rs` tests module):
    - `test_submit_closed_session_enqueues_immediately` — closed session → 202, job_id returned, verify `q:preprocess` message enqueued, verify job record in Redis.
    - `test_submit_open_session_preallocates_job` — open session → 202, status=queued_at_close, verify session state = awaiting_close_and_process, handoff config stored in Redis.
    - `test_submit_awaiting_close_and_process_is_idempotent` — submit twice while open → same job_id both times, no duplicate jobs.
    - `test_submit_already_submitted_returns_existing` — session already submitted (state=submitted) → 200 with same job_id.
    - `test_submit_expired_session_returns_410` — expired session → 410 Gone.
    - `test_submit_not_found_returns_404` — non-existent session_id → 404.
    - `test_submit_closed_no_recording_file` — session closed but recording file missing → appropriate error (500 or 422).
    - `test_submit_closed_then_resubmit_idempotent` — submit closed session twice → same job_id, no duplicate q:preprocess messages.

- **Category**: `ultrabrain` | Skills: [`programming`]
- **Verify**: `cargo test -p live-gateway` — 8 handoff endpoint tests pass

### Task 2: Auto-fire on session close

- **WHERE**: `services/live-gateway/src/state_machine.rs` (extend), `services/live-gateway/src/handoff.rs` (extend)
- **HOW** (TDD):
  - **`state_machine.rs`** — extend `transition_to_closed()` or the session-close handler:
    - When last WebSocket disconnects and session transitions to `closed`:
      1. Check if session state was `awaiting_close_and_process` BEFORE the transition.
      2. If yes: call `handoff::auto_fire_on_close(session_id, redis, ...)`.
      3. If no: transition to `closed` as normal (no handoff).
    - The check MUST happen before the state is overwritten to `closed`. Read current state, decide, then transition.

  - **`handoff.rs`** — `pub async fn auto_fire_on_close(session_id: Uuid, redis: &RedisClient, queue: &QueueProducer, shared_volume_path: &Path) -> Result<()>`:
    1. Read `session:{id}:handoff` from Redis → deserialize `StoredHandoffConfig`.
    2. Use the pre-allocated `job_id` (NOT a new one).
    3. Verify recording file exists at `{shared_volume_path}/live/{session_id}/recording.raw`.
    4. Create job record in Redis hash `job:{job_id}` with fields from stored config:
       - `status = "pending"`
       - `source = "live_session"`
       - `session_id = {session_id}`
       - `webhook_url`, `escalation_width`, `keyterms`, `speaker_source` from config
       - `created_at = <ISO 8601>`
    5. Enqueue `q:preprocess` with `PreprocessMessage { job_id, audio_path: "/data/audio/live/{session_id}/recording.raw" }`.
    6. Store `session:{id}:job_id = job_id`.
    7. Delete `session:{id}:handoff` (handoff config consumed, no longer needed).
    8. Transition session state to `submitted` (or keep `closed` with `job_id` field — finalize-worker uses `job_id` for lookup regardless).
    9. Log INFO: `"session {id} auto-submitted to async pipeline, job {job_id}"`.

  - **Race condition consideration**:
    - What if two WebSockets disconnect simultaneously? The state machine must be atomic — only one transition to `closed` succeeds. The `awaiting_close_and_process` check and transition MUST happen in the same Redis transaction (MULTI/EXEC or Lua script).
    - Implementation: use a Lua script or Redis `WATCH` on the session state key to atomically check-and-transition.

  - **Tests**:
    - `test_auto_fire_on_close_with_awaiting_close_and_process` — create session, submit-for-processing while OPEN (state → awaiting_close_and_process), stream more audio, close session → verify q:preprocess enqueued with pre-allocated job_id, verify job record in Redis, verify session state = submitted.
    - `test_auto_fire_recording_file_path_correct` — verify the `audio_path` field in the enqueued `PreprocessMessage` matches `/data/audio/live/{session_id}/recording.raw`.
    - `test_no_auto_fire_without_submit` — close session that was never submitted → no q:preprocess message, state = closed, no job_id.
    - `test_auto_fire_all_audio_included` — submit while open, stream more audio, close → the recording file should contain ALL audio (pre-submit + post-submit), verified by checking file size or content in test.
    - `test_race_condition_double_close` — simulate two simultaneous close attempts → only one auto-fire, no duplicate jobs.

- **Category**: `ultrabrain` | Skills: [`programming`, `debugging`]
- **Verify**: `cargo test -p live-gateway` — 5 auto-fire tests pass

### Task 3: Retention sweep for unclaimed sessions

- **WHERE**: `services/live-gateway/src/reaper.rs` (NEW), `services/live-gateway/src/main.rs` (spawn background task)
- **HOW** (TDD):
  - **`reaper.rs`** — `pub struct SessionReaper { redis: RedisClient, shared_volume_path: PathBuf, ttl_seconds: u64, interval_seconds: u64 }`:
    - `pub async fn run(self) -> !` — infinite loop, tokio::spawn'd from main:
      1. `tokio::time::sleep(interval).await`.
      2. Query Redis for sessions: scan keys matching `session:*:state` where value is `closed`.
      3. For each closed session:
         a. Read `closed_at` timestamp from session hash.
         b. If `now - closed_at > ttl_seconds`:
            - Delete recording file: `std::fs::remove_file({shared_volume_path}/live/{session_id}/recording.raw)` — log and continue if file missing (already cleaned).
            - Delete session state from Redis: `DEL session:{id}`, `DEL session:{id}:*` (all session keys).
            - Set state to `expired` as a tombstone (short TTL, e.g. 1 hour) to prevent re-scanning and for idempotency.
         c. If `ttl` not exceeded → skip.
      4. **Guard: NEVER expire `awaiting_close_and_process` sessions**. These are claimed — someone submitted for processing and is waiting for the session to close. The sweep only looks at `closed` state sessions.
      5. Log INFO per session: `"session {id} expired and cleaned up"`.
      6. Loop.

  - **Config** (`services/live-gateway/src/config.rs` or config file):
    ```rust
    pub struct ReaperConfig {
        /// How long a closed but unsubmitted session lives before cleanup.
        /// PRD live §6: validated to [3600, 86400] seconds (1 hour to 24 hours).
        pub unclaimed_session_ttl_seconds: u64,
        /// How often the reaper scans for expired sessions.
        pub reaper_interval_seconds: u64,
    }
    ```
    - Default `unclaimed_session_ttl_seconds`: 3600 (1 hour).
    - Default `reaper_interval_seconds`: 300 (5 minutes).
    - Validation on startup: panic if `unclaimed_session_ttl_seconds < 3600 || unclaimed_session_ttl_seconds > 86400`.

  - **`main.rs`** — on live-gateway startup:
    ```rust
    let reaper = SessionReaper::new(redis.clone(), shared_volume_path.clone(), config.reaper.unclaimed_session_ttl_seconds, config.reaper.reaper_interval_seconds);
    tokio::spawn(async move { reaper.run().await });
    ```
    The reaper runs as a background task in the same process. No separate service needed for this lightweight sweep.

  - **Edge cases**:
    - Recording file already deleted (manual cleanup, disk failure) → `remove_file` returns `NotFound` → log debug, continue, still delete Redis keys.
    - Redis keys already deleted → `DEL` on missing keys is a no-op → safe.
    - Session in `awaiting_close_and_process` for longer than TTL → NEVER expired. The PRD explicitly says claimed sessions are preserved. If the session never closes, the reaper never touches it. A separate admin cleanup for stale `awaiting_close_and_process` sessions could be added later but is out of scope for Phase 14.
    - Reaper crash → tokio::spawn'd task panic kills the process (live-gateway should fail loudly, then restart). Alternatively, wrap in a loop that logs and retries.

  - **Tests** (use `tokio::test` with time mocking or short TTL):
    - `test_reaper_expires_unclaimed_closed_session` — create session, close, advance clock past TTL, run reaper → verify recording file deleted, Redis session keys deleted, state = expired tombstone.
    - `test_reaper_preserves_claimed_session` — create session, submit-for-processing (state → awaiting_close_and_process), close (auto-fire → state → submitted), advance clock past TTL, run reaper → verify session NOT deleted (job is in flight).
    - `test_reaper_preserves_awaiting_close_and_process` — create session, submit-for-processing while OPEN, state = awaiting_close_and_process, advance clock past TTL → session NOT touched.
    - `test_reaper_does_not_touch_open_sessions` — open session, advance clock → NOT touched.
    - `test_reaper_cleanup_after_job_completes` — create session, submit, auto-fire, wait for async job to complete, then advance clock past TTL → eventually reaper cleans up the session (job already done, recording no longer needed). This is optional behavior — the reaper only looks at `closed` state, and `submitted` sessions might remain in `submitted` state. For simplicity: reaper only targets `closed` state. A submitted session that completed its async job can stay; its recording is safe on the shared volume.
    - `test_reaper_handles_missing_recording_file` — simulate deleted recording file → reaper logs, continues, still deletes Redis keys.
    - `test_reaper_ttl_boundary` — session closed exactly at TTL boundary → not expired (strict greater-than). Session closed at TTL + 1 second → expired.
    - `test_reaper_config_validation` — `ttl=3599` → panic on startup. `ttl=86401` → panic.

- **Category**: `unspecified-high` | Skills: [`programming`]
- **Verify**: `cargo test -p live-gateway` — 8 reaper tests pass

### Task 4: Integration with async pipeline gateway

- **WHERE**: `services/live-gateway/src/handoff.rs` (extend)
- **HOW**:
  - When enqueuing an async job for a live session (both immediate `closed` path and auto-fire path), the live-gateway acts as a thin wrapper around the existing async pipeline ingestion. No new pipeline logic.

  - **Job record creation** (mirrors async gateway's POST /v1/transcriptions handler):
    1. Create job record in Redis hash `job:{job_id}`:
       ```
       HSET job:{job_id}
         status            "pending"
         source            "live_session"         ← NEW field, distinguishes from direct uploads
         session_id        "{session_id}"         ← NEW field, backlink to live session
         webhook_url       "{url or empty}"
         escalation_width  "{int}"
         keyterms          "{JSON array or empty}"
         speaker_source    "{JSON or empty}"
         num_speakers      "{int or empty}"
         created_at        "{ISO 8601}"
       ```
       The `source` and `session_id` fields are new. They don't affect pipeline processing but are useful for observability and debugging.
    2. The audio for the async job IS the session recording file on the shared volume at `/data/audio/live/{session_id}/recording.raw`.
    3. Enqueue `q:preprocess`:
       ```json
       {
         "job_id": "uuid",
         "audio_path": "/data/audio/live/{session_id}/recording.raw"
       }
       ```
    4. From here, the async pipeline takes over completely:
       - `preprocess-worker`: reads the file from the shared volume, runs VAD, writes segments to shared volume
       - `diarize-worker` + `transcribe-worker`: consume fan-out queues, process segments
       - `align-merge-worker` → `escalate-reconcile-worker` → `speaker-label-worker` → `finalize-worker`
       - `finalize-worker`: persists result to Redis + Postgres, publishes completion pub/sub, fires webhook

  - **The live-gateway does NOT**:
    - Hold a connection waiting for the async result
    - Track pipeline progress (caller polls `GET /v1/transcriptions/{job_id}` or uses webhook)
    - Re-implement any pipeline stage

  - **File lifecycle on shared volume**:
    - Live session recording: `/data/audio/live/{session_id}/recording.raw`
    - Async pipeline segments (preprocess-worker writes): `/data/audio/live/{session_id}/segments/seg_*.wav`
    - Both live under the same `session_id` directory on the shared volume
    - The preprocess-worker expects `audio_path` to point to a valid WAV/RAW file — the recording file must match the format expected by `sap-audio::io::read_audio`

  - **Recording file format**: ensure the live-gateway writes the recording in a format compatible with the async pipeline's audio reader. If the live-gateway records raw PCM, it should either write a WAV header or the preprocess-worker must handle raw PCM. (Design decision for implementation: write WAV with header during recording, then the async pipeline reads it seamlessly.)

  - **`PreprocessMessage` compatibility**:
    - Existing field: `audio_path: String` — the preprocess-worker reads this path.
    - The live session audio path (`/data/audio/live/{session_id}/recording.raw`) works as-is because the preprocess-worker uses `sap-audio::io::read_audio` which opens by path, regardless of whether the file came from a direct upload or a live recording.

  - **Tests**:
    - `test_live_handoff_enqueues_correct_preprocess_message` — submit closed session → verify `PreprocessMessage` enqueued to `q:preprocess` with correct `audio_path`.
    - `test_live_handoff_job_record_has_source_field` — verify Redis hash `job:{job_id}` contains `source = "live_session"` and `session_id`.
    - `test_async_pipeline_processes_live_recording` — integration: submit closed session with real (or synthetic) recording file → assert async pipeline picks up the job, all stages complete, result available via `GET /v1/transcriptions/{job_id}`. (This test crosses live-gateway + full async pipeline; it belongs in the E2E test suite — see Task 5.)
    - `test_recording_file_format_compatible` — verify preprocess-worker can read the live-gateway's recording file format without error.

- **Category**: `unspecified-high` | Skills: [`programming`]
- **Verify**: `cargo test -p live-gateway` — handoff tests verify correct PreprocessMessage + job record; `cargo test --test live_handoff` — integration test verifies end-to-end pipeline processing

### Task 5: E2E live-to-async handoff test

- **WHERE**: `tests/e2e/live_handoff.rs` (NEW)
- **HOW** — 8 scenarios covering all states, idempotency, auto-fire, retention, and full pipeline integration:

  1. **Submit closed session → async pipeline produces result**:
     - Full stack: redis + postgres + live-gateway + all async pipeline workers (preprocess, diarize, transcribe, align-merge, escalate-reconcile, speaker-label, finalize)
     - Create live session + stream audio via WebSocket + close session
     - `POST /v1/live-sessions/{id}/submit-for-processing` → receive 202 + `job_id`
     - Poll `GET /v1/transcriptions/{job_id}` → status `pending` → `processing` → `complete`
     - Verify result includes: segments (with text, confidence, speaker clusters), language detection, segments per expected speaker count
     - Verify response matches PRD §7 `TranscriptResult` schema

  2. **Submit while open → auto-fire on close → result includes all audio**:
     - Create session, start streaming
     - `POST /v1/live-sessions/{id}/submit-for-processing` while OPEN → 202, status=`queued_at_close`
     - Stream MORE audio after submit
     - Close session
     - Verify async job auto-fires (poll `GET /v1/transcriptions/{job_id}` until complete)
     - Verify result text includes words from BOTH pre-submit and post-submit audio (all recording captured)

  3. **Idempotent double-submit on open session**:
     - Create open session
     - `POST /v1/live-sessions/{id}/submit-for-processing` → 202, `job_id=A`
     - `POST /v1/live-sessions/{id}/submit-for-processing` again → 200 (or 202), same `job_id=A`, no second job
     - Close session → verify exactly ONE job enqueued (auto-fire)
     - Verify async pipeline completes once, not twice

  4. **Idempotent double-submit on closed session**:
     - Create session, stream, close
     - `POST /v1/live-sessions/{id}/submit-for-processing` → 202, `job_id=A`
     - `POST /v1/live-sessions/{id}/submit-for-processing` again → 200, same `job_id=A`
     - Verify only ONE `PreprocessMessage` enqueued to `q:preprocess`
     - Verify ONE async job completes

  5. **awaiting_close_and_process session re-submitted**:
     - Create open session, submit-for-processing → state = awaiting_close_and_process
     - Submit again → returns same job_id, state unchanged
     - Close → auto-fire with pre-allocated job_id

  6. **Retention sweep: unclaimed closed session deleted after TTL**:
     - Use short TTL in test config (e.g., 2 seconds)
     - Create session, stream, close WITHOUT submitting
     - Wait for TTL + reaper interval
     - Verify recording file deleted from shared volume
     - Verify Redis session keys deleted
     - Verify session state = expired (or tombstoned)

  7. **Retention sweep: claimed session (awaiting_close_and_process) NOT deleted**:
     - Use same short TTL
     - Create session, submit-for-processing while OPEN → state = awaiting_close_and_process
     - Wait well past TTL
     - Verify session NOT deleted, recording file still present
     - Close session → auto-fire still works (recording intact)

  8. **Webhook delivery on live-submitted job**:
     - Create session, stream, close, submit → receive job_id
     - Submit-for-processing includes `webhook_url` pointing to test receiver (wiremock or test HTTP server)
     - Wait for async pipeline to complete
     - Verify webhook POST received with correct `TranscriptResult` payload
     - Verify webhook payload includes `job_id` matching submitted ID

- **Category**: `deep` | Skills: [`programming`, `debugging`]
- **Verify**: `cargo test --test live_handoff` passes all 8 scenarios

---

## Acceptance Criteria

- [ ] `POST /v1/live-sessions/{id}/submit-for-processing` on closed session → 202 with `queued_immediate`, async job enqueued to `q:preprocess`
- [ ] `POST /v1/live-sessions/{id}/submit-for-processing` on open session → 202 with `queued_at_close`, pre-allocated job_id returned, session state = `awaiting_close_and_process`
- [ ] Auto-fire: session closes while in `awaiting_close_and_process` → async job created with pre-allocated job_id, recording file path correct in `PreprocessMessage`
- [ ] Auto-fire records ALL audio: pre-submit + post-submit audio included in the recording file consumed by async pipeline
- [ ] Idempotent: calling submit-for-processing twice (open or closed) returns same `job_id`, no duplicate jobs, no duplicate `q:preprocess` messages
- [ ] Session state transitions correctly: `open` → submit → `awaiting_close_and_process` → close → `submitted`
- [ ] Session states return correct HTTP codes: `awaiting_close_and_process` → 200, `submitted` → 200, `expired` → 410, not found → 404
- [ ] Job record in Redis includes `source = "live_session"` and `session_id` fields for observability
- [ ] Async pipeline processes live session recording correctly: all stages (preprocess through finalize) complete
- [ ] Async result retrievable via existing `GET /v1/transcriptions/{job_id}` — no new retrieval endpoint
- [ ] Webhook delivery works (if `webhook_url` provided in submit-for-processing payload)
- [ ] Retention sweep: closed unclaimed sessions deleted after `unclaimed_session_ttl_seconds`
- [ ] Retention sweep: sessions in `awaiting_close_and_process` state NEVER expired (claimed by definition)
- [ ] Retention sweep: recording file + Redis session state both cleaned up on expiry
- [ ] `unclaimed_session_ttl_seconds` config validated to [3600, 86400] range on startup
- [ ] Race condition: simultaneous close events trigger exactly one auto-fire (atomic state transition)
- [ ] Live-gateway crash after submit but before close → on restart, session state recoverable from Redis (handoff config persists)
- [ ] No regression on existing live-gateway routes (WebSocket streaming, session management)
- [ ] No regression on existing async pipeline (direct uploads via POST /v1/transcriptions still work)

---

## Commit Strategy

Branch: `phase-14-async-handoff`

Atomic commits (in dependency order):

1. `feat(live-gateway): add submit-for-processing endpoint with state-dependent behavior`
   - `services/live-gateway/src/handoff.rs` (NEW): handler for all 5 session states
   - `services/live-gateway/src/routes.rs` (extend): POST route + auth + input validation
   - `services/live-gateway/src/config.rs` (extend): shared volume path config
   - Tests: 8 endpoint tests covering closed/open/awaiting/submitted/expired/not-found/no-recording/idempotent

2. `feat(live-gateway): add auto-fire on close for awaiting_close_and_process sessions`
   - `services/live-gateway/src/state_machine.rs` (extend): check handoff state on close transition, atomic Lua/Redis transaction
   - `services/live-gateway/src/handoff.rs` (extend): auto_fire_on_close function, pre-allocated job_id reuse
   - Tests: 5 auto-fire tests covering normal flow, file path, no-submit skip, all-audio, race condition

3. `feat(live-gateway): add unclaimed session retention sweep`
   - `services/live-gateway/src/reaper.rs` (NEW): SessionReaper with configurable TTL + interval
   - `services/live-gateway/src/main.rs` (extend): spawn reaper background task
   - `services/live-gateway/src/config.rs` (extend): reaper config with TTL validation
   - Tests: 8 reaper tests covering expiry, claimed-session preservation, awaiting-close preservation, open-session skip, missing file, TTL boundary, config validation

4. `feat(live-gateway): integrate handoff with async pipeline q:preprocess`
   - `services/live-gateway/src/handoff.rs` (extend): job record creation with `source` + `session_id` fields, PreprocessMessage enqueue with live recording path
   - Tests: verify correct PreprocessMessage shape, job record fields, recording file format compatibility

5. `test(e2e): add live-to-async handoff integration test`
   - `tests/e2e/live_handoff.rs` (NEW): 8 scenarios
   - Covers: closed submit, open submit + auto-fire, idempotent double-submit (open + closed), re-submit awaiting, retention sweep claimed + unclaimed, webhook delivery
