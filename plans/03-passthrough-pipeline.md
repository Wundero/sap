# Phase 03: Redis + Shared Volume + Stage-Worker Skeleton (Passthrough)

**Goal**: Full end-to-end passthrough pipeline: gateway → preprocess → fan-out → diarize+transcribe → fan-in → align-merge → escalate(no-op) → speaker-label(no-op) → finalize → held connection + webhook. No real models; workers pass stubs through.

**Dependencies**: Phase 01 (shared crates, Redis, infra). Phase 02 NOT required — workers use stub model clients, not real services.

## Architecture Flow (this phase)

```
POST /v1/transcriptions (multipart audio)
    → gateway writes audio to shared volume
    → enqueue q:preprocess
    → hold connection (Redis pub/sub)

preprocess-worker:
    → consume q:preprocess
    → VAD (earshot) + write segments to shared volume
    → fan-out: enqueue q:diarize + q:transcribe-primary (parallel)

diarize-worker:                   transcribe-worker:
    → consume q:diarize               → consume q:transcribe-primary
    → call stub diarization           → call stub transcription
    → store result in job hash        → store result in job hash
    → HSETNX diarize_done             → HSETNX transcribe_done
    → if transcribe_done:             → if diarize_done:
        enqueue q:align-merge             enqueue q:align-merge

align-merge-worker:
    → consume q:align-merge
    → merge diarization turns + transcript words
    → enqueue q:escalate-reconcile

escalate-reconcile-worker (no-op, width=0):
    → consume q:escalate-reconcile
    → passthrough
    → enqueue q:speaker-label

speaker-label-worker (no-op passthrough):
    → consume q:speaker-label
    → no speaker_source → passthrough
    → enqueue q:finalize

finalize-worker:
    → consume q:finalize
    → assemble final result
    → persist to Redis + Postgres
    → publish completion pub/sub
    → POST webhook (if configured)
    → fire-and-forget q:enrollment-update

gateway (completion):
    → receive pub/sub message
    → respond on held connection with result
```

## Detailed Tasks

### Task 1: gateway service
- **WHERE**: `services/gateway/Cargo.toml`, `services/gateway/src/main.rs`, `services/gateway/src/routes.rs`, `services/gateway/src/held_connection.rs`, `services/gateway/src/config.rs`, `services/gateway/package.json`
- **HOW** (TDD — write integration test first):
  - `Cargo.toml`: Binary. Dependencies: axum, tokio, serde+serde_json, redis, uuid, chrono, tower-http (cors, trace), anyhow, tracing, sap-core, sap-queue, sap-redis, sap-audio.
  - `config.rs`: `GatewayConfig { port, redis_url, shared_volume_path, max_http_wait_seconds (default 0) }`. From env vars + mounted config file.
  - `routes.rs`:
    - `POST /v1/transcriptions`: Accept multipart form-data with `audio` file field + `request` JSON field (matching sap-core `TranscriptionRequest`).
      - Create JobId (UUID v4)
      - Write audio to `{shared_volume_path}/{job_id}/original.wav`
      - Create job record in Redis hash: `job:{job_id}` with fields: status=pending, created_at, request_json, stages=\{\}
      - Enqueue `q:preprocess` with `PreprocessMessage { job_id, audio_path }`
      - Start held connection: spawn task that waits on Redis pub/sub channel `job:{job_id}:complete` via `sap-redis::CompletionBridge`
      - If `max_http_wait_seconds > 0`, add timeout that responds 202 with job_id if exceeded
      - On completion signal: parse result from Redis, respond 200 with `TranscriptResult`
    - `GET /v1/transcriptions/{job_id}`: Look up job in Redis (fallback to Postgres). If complete, return 200 with result. If pending, return 202 with status. If not found, 404.
    - `GET /health`: 200 OK
  - `held_connection.rs`: `HeldConnection` struct managing the pub/sub wait + timeout logic. `async fn wait_for_job(job_id, redis_client, timeout) -> Result<TranscriptResult>`. Handles client disconnect (stop waiting but don't cancel job).
  - Tests: Write failing integration test FIRST: mock Redis + multipart POST → held connection receives result. Test timeout behavior. Test GET endpoint status responses.
- **Category**: `ultrabrain` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test -p gateway` (integration tests with fake Redis); `cargo build -p gateway`; `cargo run -p gateway` starts HTTP server on configured port

### Task 2: preprocess-worker
- **WHERE**: `services/preprocess-worker/Cargo.toml`, `services/preprocess-worker/src/main.rs`, `services/preprocess-worker/src/handler.rs`, `services/preprocess-worker/package.json`
- **HOW** (TDD — test handler first):
  - `main.rs`: Consume `q:preprocess` via `sap-redis::StreamConsumer` with consumer group `preprocess`. For each message: call handler, ACK only after downstream enqueue succeeds (PRD §4.4 contract).
  - `handler.rs`: `async fn process(msg: PreprocessMessage) -> Result<()>`:
    1. Read audio from `{shared_volume_path}/{job_id}/original.wav` via `sap-audio::io`
    2. Run VAD via `earshot` (`sap-audio::vad::VadDetector`) → get speech segments
    3. For each segment: write to `{shared_volume_path}/{job_id}/segments/seg_{n}.wav`
    4. Update job hash in Redis: `preprocess_done = true`, `segment_count = N`
    5. Fan-out: enqueue `q:diarize` with `DiarizeMessage { job_id, audio_path, num_speakers }` AND enqueue `q:transcribe-primary` with `TranscribeMessage { job_id, audio_path, keyterms }`
  - Tests: `cargo test` with fake Redis + synthetic WAV (from sap-testutil) → assert VAD segments detected, both downstream queues enqueued, ack after enqueue
- **Category**: `unspecified-high` | **Skills**: [`programming`]
- **Verify**: `cargo test -p preprocess-worker`; `cargo build`

### Task 3: diarize-worker (stub/passthrough)
- **WHERE**: `services/diarize-worker/Cargo.toml`, `services/diarize-worker/src/main.rs`, `services/diarize-worker/src/handler.rs`, `services/diarize-worker/package.json`
- **HOW** (TDD):
  - `main.rs`: Consume `q:diarize` via consumer group `diarize`.
  - `handler.rs`:
    1. Read job state from Redis
    2. Stub diarization call (return 1 speaker: `{ turns: [{ start: 0, end: audio_duration, speaker: "SPEAKER_00" }] }`)
    3. Store diarization result in job hash: `diarization_result = {turns_json}`
    4. Fan-in check via `sap-redis::fanin::FanInGate`:
       - `HSETNX job:{id} diarize_done true`
       - Check if `transcribe_done` exists
       - If BOTH done → enqueue `q:align-merge` with `AlignMergeMessage { job_id }`
       - If only diarize done → return (wait for transcribe)
    5. ACK message after enqueue (or after setting flag if no enqueue)
  - Tests: Test fan-in exactly-once: simulate transcribe first, then diarize → assert `q:align-merge` enqueued once. Simulate diarize first, transcribe second → same. Ensure double-redelivery doesn't double-enqueue (idempotent HSETNX).
- **Category**: `unspecified-high` | **Skills**: [`programming`]
- **Verify**: `cargo test -p diarize-worker` (fan-in logic tests)

### Task 4: transcribe-worker (stub/passthrough)
- **WHERE**: `services/transcribe-worker/Cargo.toml`, `services/transcribe-worker/src/main.rs`, `services/transcribe-worker/src/handler.rs`, `services/transcribe-worker/package.json`
- **HOW** (TDD):
  - `main.rs`: Consume `q:transcribe-primary` via consumer group `transcribe`.
  - `handler.rs`:
    1. Stub transcription call: return `{ text: "stub transcript", tokens: [{ text: "stub", confidence: 0.99 }, ...], language: "en", segments: [{ start: 0, end: audio_duration, text: "stub transcript" }] }`
    2. Store in job hash: `transcription_result = {result_json}`
    3. Fan-in check (mirror of diarize-worker):
       - `HSETNX job:{id} transcribe_done true`
       - Check `diarize_done`
       - If BOTH done → enqueue `q:align-merge`
    4. ACK after enqueue
  - Tests: Same fan-in tests as diarize-worker but from transcribe side.
- **Category**: `unspecified-high` | **Skills**: [`programming`]
- **Verify**: `cargo test -p transcribe-worker` (fan-in logic tests)

### Task 5: align-merge-worker (passthrough merge)
- **WHERE**: `services/align-merge-worker/Cargo.toml`, `services/align-merge-worker/src/main.rs`, `services/align-merge-worker/src/handler.rs`, `services/align-merge-worker/src/merge.rs`, `services/align-merge-worker/package.json`
- **HOW** (TDD):
  - `merge.rs`: `fn merge_segments(diarization: Vec<DiarizationTurn>, transcription: StubTranscript) -> Vec<Segment>`. For passthrough phase: simply overlay timestamps. Each diarization turn gets the transcript text that falls within its time range. Stub: return single segment spanning full duration.
  - `handler.rs`:
    1. Consume `q:align-merge`
    2. Read diarization_result + transcription_result from job hash
    3. Call `merge_segments()`
    4. Store `merged_segments` in job hash
    5. Enqueue `q:escalate-reconcile` with `EscalateReconcileMessage { job_id, escalation_width: 0, escalation_threshold: None, qa_flag_threshold: None }`
    6. ACK after enqueue
  - Tests: Merge with synthetic results → correct segment count, timestamp ordering.
- **Category**: `unspecified-high` | **Skills**: [`programming`]
- **Verify**: `cargo test -p align-merge-worker` (merge correctness)

### Task 6: escalate-reconcile-worker (no-op, escalation_width=0)
- **WHERE**: `services/escalate-reconcile-worker/Cargo.toml`, `services/escalate-reconcile-worker/src/main.rs`, `services/escalate-reconcile-worker/src/handler.rs`, `services/escalate-reconcile-worker/package.json`
- **HOW**:
  - `handler.rs`:
    1. Consume `q:escalate-reconcile`
    2. Check `escalation_width`: 0 → pass through segments unchanged
    3. Set `escalated: false`, `agreement_score: null`, `flagged_for_review: false`, `hypotheses: null` on all segments
    4. Store updated segments in job hash
    5. Enqueue `q:speaker-label` with `SpeakerLabelMessage { job_id, speaker_source: None }`
    6. ACK after enqueue
  - Tests: verify passthrough preserves segment data, width=0 path works.
- **Category**: `quick` | **Skills**: [`programming`]
- **Verify**: `cargo test -p escalate-reconcile-worker`

### Task 7: speaker-label-worker (no-op passthrough)
- **WHERE**: `services/speaker-label-worker/Cargo.toml`, `services/speaker-label-worker/src/main.rs`, `services/speaker-label-worker/src/handler.rs`, `services/speaker-label-worker/package.json`
- **HOW**:
  - `handler.rs`:
    1. Consume `q:speaker-label`
    2. No `speaker_source` → set `speaker.label = null`, `speaker.confidence = null` for all segments (`cluster_id` already set from diarization)
    3. Store updated segments
    4. Enqueue `q:finalize` with `FinalizeMessage { job_id, webhook_url }`
    5. ACK after enqueue
  - Tests: verify null labels, passthrough.
- **Category**: `quick` | **Skills**: [`programming`]
- **Verify**: `cargo test -p speaker-label-worker`

### Task 8: finalize-worker
- **WHERE**: `services/finalize-worker/Cargo.toml`, `services/finalize-worker/src/main.rs`, `services/finalize-worker/src/handler.rs`, `services/finalize-worker/src/webhook.rs`, `services/finalize-worker/package.json`
- **HOW** (TDD):
  - `handler.rs`:
    1. Consume `q:finalize`
    2. Read all segments from job hash
    3. Assemble `TranscriptResult { segments }`
    4. Serialize and store in job hash: `result = {json}`
    5. Update job status to `completed` in Redis hash + Postgres `jobs` table
    6. Publish completion via `sap-redis::pubsub::CompletionBridge::publish_completion(job_id, result)`
    7. `webhook.rs`: If `webhook_url` set → async POST to webhook_url with result JSON. Best-effort (failure logged but doesn't affect job completion). Timeout 30s. Retry once.
    8. Fire-and-forget: enqueue `q:enrollment-update` (no-op for this phase)
    9. ACK AFTER pub/sub publish + webhook fire (to prevent lost completion)
  - Tests: wiremock verify webhook POST shape, pub/sub delivery, result JSON matches PRD §7 schema.
- **Category**: `ultrabrain` | **Skills**: [`programming`, `security-review`]
- **Verify**: `cargo test -p finalize-worker` (webhook via wiremock, pub/sub delivery); assert result JSON validates against PRD §7 schema

### Task 9: E2E passthrough integration test
- **WHERE**: `tests/e2e/passthrough.rs` (workspace-level integration test), `tests/e2e/fixtures/sample_audio.wav`
- **HOW** (TDD — RED first):
  1. Start docker compose with redis + postgres + all workers (use stub model services or skip model services)
  2. `POST /v1/transcriptions` with sample audio WAV
  3. Assert response received on held connection (200 with TranscriptResult)
  4. Assert webhook POST received (if webhook_url provided) — use wiremock or test webhook receiver
  5. Assert job state in Redis shows all stages completed
  6. Assert result JSON matches expected schema
  7. `GET /v1/transcriptions/{job_id}` returns same result
  8. Test timeout behavior: set `max_http_wait_seconds=1`, fast job → 200; slow job → 202
  9. Test client disconnect: kill HTTP connection early, verify job still completes to webhook
- **Category**: `deep` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test --test passthrough` passes all scenario assertions

## Acceptance Criteria
- [ ] POST audio → response received on held connection within timeout
- [ ] Webhook POST received with correct payload
- [ ] All 8 stage services traversed (verified via Redis job hash stage flags)
- [ ] Job state persisted in Redis + Postgres
- [ ] GET `/v1/transcriptions/{id}` returns status → result → 404 correctly
- [ ] max_http_wait_seconds timeout works (202 response, job continues)
- [ ] Client disconnect doesn't cancel job (webhook still fires)
- [ ] Fan-in exactly-once: q:align-merge enqueued exactly once regardless of worker completion order
- [ ] Messages ACK'd only after downstream enqueue succeeds

## Commit Strategy
Branch: `phase-03-passthrough`
Atomic commits (in dependency order):
1. `feat(gateway): add HTTP API with multipart upload, held connection, and job status`
2. `feat(preprocess): add VAD-based preprocessing worker with fan-out`
3. `feat(diarize): add diarization worker with stub + fan-in logic`
4. `feat(transcribe): add transcription worker with stub + fan-in logic`
5. `feat(align-merge): add segment merge worker`
6. `feat(escalate): add no-op escalate-reconcile worker (width=0)`
7. `feat(speaker-label): add no-op speaker-label passthrough worker`
8. `feat(finalize): add finalize worker with pub/sub completion and webhook delivery`
9. `test: add end-to-end passthrough pipeline integration test`
10. `chore: add per-service package.json wrappers for turborepo`
