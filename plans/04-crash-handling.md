# Phase 04: Crash Handling Validation

**Goal**: Prove PRD §4.4 — Redis Streams with consumer groups ensure a worker crash retries only that stage, not the whole pipeline. Killing a worker mid-job recovers via XAUTOCLAIM reclamation, idempotent handlers prevent duplicate work, and dead-letter routing prevents infinite retry.

**Dependencies**: Phase 03 (passthrough pipeline must exist with all 8 workers + Redis consumer groups + shared volume + pub/sub completion).

## Architecture (this phase)

```
Worker crash scenario:
    diarize-worker processing message for job X
    → SIGKILL before ACK
    → message sits in diarize consumer group PEL (Pending Entries List)

XAUTOCLAIM reaper (sap-redis, background task):
    → every 30s: XAUTOCLAIM diarize PEL, min-idle 60s
    → claims stalled message for current consumer
    → checks delivery_count in job hash
    → delivery_count < 3: increment count, re-process message
    → delivery_count >= 3: move to q:dead-letter, set job status=failed

dlq-monitor (gateway background task):
    → consume q:dead-letter
    → ERROR log with full context
    → update Postgres: status='failed', error_message='stage {X} failed after {N} retries'
    → expose via GET /v1/dead-letter (optional admin endpoint)

Each stage handler (idempotency guard):
    handler(job_id):
        if Redis HGET job:{job_id} {stage}_done == "true":
            log INFO "stage already complete, skipping"
            enqueue next stage  // must still happen — downstream might be waiting
            return Ok
        // do work
        // set {stage}_done = true
        // enqueue next stage
        // ACK
```

## Detailed Tasks

### Task 1: XAUTOCLAIM reaper in sap-redis

- **WHERE**: `crates/sap-redis/src/consumer.rs` (extend existing `StreamConsumer`), `crates/sap-redis/src/dead_letter.rs` (new), `crates/sap-queue/src/lib.rs` (add `QUEUE_DEAD_LETTER` constant)
- **HOW** (TDD — write reaper integration test first):
  - `consumer.rs`: Add `ReaperConfig` struct and `reap_stale_messages()` method to `StreamConsumer`:
    ```rust
    pub struct ReaperConfig {
        pub min_idle_ms: u64,          // default 60_000 (60s)
        pub claim_interval_secs: u64,  // default 30
        pub max_delivery_count: u32,   // default 3
        pub dead_letter_stream: String, // default "q:dead-letter"
    }

    impl StreamConsumer {
        /// Spawn background task that periodically runs XAUTOCLAIM
        /// on the consumer group's PEL and re-processes claimed messages.
        pub fn start_reaper(&self, config: ReaperConfig, handler: Arc<dyn MessageHandler>)

        /// Single XAUTOCLAIM invocation. Returns claimed message IDs.
        async fn reclaim_stale(&self, config: &ReaperConfig) -> Vec<StreamId>
    }
    ```
  - Reaper logic per claimed message:
    1. Read current `delivery_count` from `job:{job_id}` Redis hash (default 0)
    2. If `delivery_count >= max_delivery_count`: XACK original message, XADD to `q:dead-letter` with metadata (job_id, stage, last_error, delivery_count, original_message_id), log ERROR
    3. Else: increment `delivery_count` in hash, log WARN with job_id + stage + current count, call handler again (same handler as normal consumption)
    4. Handler's own success path will ACK normally; if it fails again, next reaper cycle catches it
  - `dead_letter.rs`: `DeadLetterMessage` type (serde):
    ```rust
    pub struct DeadLetterMessage {
        pub job_id: JobId,
        pub stage: String,
        pub original_message_id: String,
        pub delivery_count: u32,
        pub last_error: String,
        pub moved_at: chrono::DateTime<chrono::Utc>,
    }
    ```
  - `sap-queue/src/lib.rs`: Add `pub const QUEUE_DEAD_LETTER: &str = "q:dead-letter";`
  - Tests (in `crates/sap-redis/tests/reaper.rs`):
    - `test_reaper_claims_stale_message`: inject message into PEL without ACK (call XADD + XREADGROUP, then manually simulate crash by dropping consumer without XACK), wait for reaper cycle, assert message reclaimed and handler called again
    - `test_reaper_exceeds_delivery_count`: inject message, set `delivery_count = 3` in hash, run reaper, assert message moved to `q:dead-letter`, assert NOT re-delivered to handler
    - `test_reaper_delivery_count_incremented`: inject message, set `delivery_count = 1`, run reaper, assert `delivery_count` incremented to 2, handler called
    - `test_reaper_noop_when_acked`: inject message, XACK it normally, run reaper, assert no messages claimed
- **Category**: `ultrabrain` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test -p sap-redis` — all reaper tests pass; `cargo test -p sap-redis --test reaper`

### Task 2: Idempotent stage handlers across all workers

- **WHERE**: `services/preprocess-worker/src/handler.rs`, `services/diarize-worker/src/handler.rs`, `services/transcribe-worker/src/handler.rs`, `services/align-merge-worker/src/handler.rs`, `services/escalate-reconcile-worker/src/handler.rs`, `services/speaker-label-worker/src/handler.rs`, `services/finalize-worker/src/handler.rs`
- **HOW** (TDD — add idempotency test to each worker FIRST):
  - Add idempotency guard at the START of each handler. Pattern:
    ```rust
    pub async fn process_job(
        redis: &mut RedisConnection,
        msg: &StageMessage,
        app_state: &AppState,
    ) -> Result<()> {
        let done_key = format!("{}_done", STAGE_NAME);
        let already_done: bool = redis
            .hget::<Option<String>>(&msg.job_key(), &done_key)
            .await?
            .is_some();

        if already_done {
            tracing::info!(
                job_id = %msg.job_id,
                stage = STAGE_NAME,
                "stage already complete, skipping work but enqueuing next stage"
            );
            enqueue_next_stage(redis, msg)?;
            return Ok(());
        }

        // ... original handler body ...

        // After successful work, atomically set done + enqueue next stage
        redis.hset(&msg.job_key(), &done_key, "true").await?;
        enqueue_next_stage(redis, msg)?;
        Ok(())
    }
    ```
  - Per-worker specifics:
    1. **preprocess-worker**: Check `preprocess_done` before VAD. If done: skip VAD, skip segment write, but still enqueue `q:diarize` + `q:transcribe-primary` (fan-out must happen to ensure downstream stages receive their message). Use `sap-redis` connection to do HSET + XADD atomically (or use MULTI/EXEC transaction).
    2. **diarize-worker**: Check `diarize_done` before calling diarization model. If done: skip model call, but still run fan-in gate (HSETNX diarize_done + check transcribe_done). Fan-in gate's HSETNX is inherently idempotent (returns false if already set). The guard prevents redundant model calls; the fan-in gate prevents double enqueue of `q:align-merge`.
    3. **transcribe-worker**: Mirror of diarize. Check `transcribe_done` before model call. Skip model if done, still run fan-in gate.
    4. **align-merge-worker**: Check `align_merge_done`. If done: skip merge computation, still enqueue `q:escalate-reconcile`.
    5. **escalate-reconcile-worker**: Check `escalate_reconcile_done`. If done: skip reconciliation, still enqueue `q:speaker-label`.
    6. **speaker-label-worker**: Check `speaker_label_done`. If done: skip labeling, still enqueue `q:finalize`.
    7. **finalize-worker**: Check `finalize_done`. If done: skip result assembly, skip Postgres write, skip webhook fire, BUT still publish pub/sub completion (gateway might be waiting on a fresh held connection). Use HSETNX for finalize_done to prevent double webhook and double pub/sub.
  - Tests per worker (in each service's `tests/` directory):
    - `test_idempotent_handler_skips_work_on_redelivery`: Run handler normally → assert `{stage}_done` set + next stage enqueued. Run handler again with same message → assert `{stage}_done` already exists → handler returns Ok without re-doing work, but next stage still enqueued (total enqueues = 2; second is harmless because downstream stage handler is also idempotent).
    - `test_idempotent_handler_passes_through`: Assert that a totally new message (different job_id) runs normally (not short-circuited by previous job's done flag).
    - For diarize/transcribe specifically: `test_fanin_idempotent_on_redelivery` — run transcribe handler twice, assert `q:align-merge` enqueued exactly once (HSETNX prevents second enqueue).
    - For finalize specifically: `test_finalize_idempotent_no_double_webhook` — run handler twice, assert webhook POST count is 1, assert pub/sub publish count is 1 (or at least that second publish is tolerated).
- **Category**: `unspecified-high` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test -p preprocess-worker`, `cargo test -p diarize-worker`, `cargo test -p transcribe-worker`, `cargo test -p align-merge-worker`, `cargo test -p escalate-reconcile-worker`, `cargo test -p speaker-label-worker`, `cargo test -p finalize-worker` — all idempotency tests pass

### Task 3: Dead-letter queue consumer and failed-job status update

- **WHERE**: `services/dlq-worker/Cargo.toml` (new binary crate), `services/dlq-worker/src/main.rs`, `services/dlq-worker/src/handler.rs`, `services/dlq-worker/package.json`
- **HOW** (TDD):
  - `Cargo.toml`: Binary crate in workspace. Dependencies: tokio, serde+serde_json, anyhow, tracing, sap-core, sap-queue, sap-redis. Dev-deps: sap-testutil.
  - `main.rs`: Standalone binary that:
    1. Creates a `StreamConsumer` on `q:dead-letter` with consumer group `dlq-monitor`
    2. For each dead-letter message:
       - Deserialize `DeadLetterMessage`
       - Log at `ERROR` level with structured fields: `job_id`, `stage`, `delivery_count`, `last_error`, `original_message_id`
       - Update Postgres `jobs` table: `UPDATE jobs SET status = 'failed', error_message = $1, updated_at = NOW() WHERE id = $2` — use `sap-core::db` or direct `sqlx` connection
       - Update Redis job hash: `job:{job_id}` → `status = "failed"`, `error_message = "..."`, `failed_stage = "{stage}"`
       - XACK the dead-letter message
       - Optionally: emit structured event (for future alerting/monitoring integration)
    3. Health endpoint on port 8090 (so docker compose can health-check it): `GET /health` → 200
  - `handler.rs`: `async fn handle_dead_letter(msg: DeadLetterMessage, pg: &PgPool, redis: &RedisClient) -> Result<()>` — encapsulates the log+update logic, testable in isolation.
  - `package.json`: Standard turborepo build wrapper.
  - Tests:
    - `test_dead_letter_updates_postgres`: Start test Postgres (testcontainers or in-memory SQLite for fast unit test), push fake DeadLetterMessage into `q:dead-letter`, consume → assert Postgres row updated with status='failed' and correct error_message.
    - `test_dead_letter_updates_redis`: Same flow, assert Redis hash `job:{id}` has `status = "failed"` and `failed_stage = "diarize"`.
    - `test_dead_letter_logs_error`: Assert tracing ERROR event emitted with correct structured fields (use `tracing-test` crate).
    - `test_dlq_health_endpoint`: `GET /health` → 200.
- **Category**: `unspecified-high` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test -p dlq-worker` all tests pass; `cargo build -p dlq-worker`; `cargo run -p dlq-worker` starts and consumes DLQ

### Task 4: Crash injection test harness (E2E)

- **WHERE**: `tests/e2e/crash_recovery.rs`, `tests/e2e/fixtures/crash_harness.rs` (helper), `docker/docker-compose.yml` (extend with restart policies and replica support)
- **HOW** (TDD — RED first: write test, run, expect failure before reaper+idempotency exist):
  - `tests/e2e/fixtures/crash_harness.rs`: Helper functions:
    ```rust
    /// Wait until a specific stage is "in progress" (not started, not done).
    /// Polls Redis job hash: {stage}_started exists but {stage}_done does not.
    async fn wait_for_stage(job_id: &JobId, stage: &str, redis: &RedisClient, timeout: Duration) -> Result<()>;

    /// Send SIGKILL to a docker compose service by name.
    /// Uses `docker kill <container>` via std::process::Command.
    async fn kill_service(service_name: &str) -> Result<()>;

    /// Wait for job to reach terminal state (completed or failed)
    async fn wait_for_job_completion(job_id: &JobId, redis: &RedisClient, timeout: Duration) -> Result<JobStatus>;

    /// Count how many times a message was consumed from a stream
    /// (by checking stream info or consumer group pending count delta)
    async fn count_stage_enqueues(job_id: &JobId, stage: &str, redis: &RedisClient) -> Result<u32>;
    ```
  - `tests/e2e/crash_recovery.rs`: Test scenarios:
    1. **Scenario: kill align-merge-worker mid-job → only align-merge retried**:
       - Start full pipeline (docker compose up with at least 1 replica per worker)
       - POST job, wait until `align_merge_started` flag exists but `align_merge_done` does not (job is mid-merge)
       - `docker kill sap-align-merge-worker-1` (hard SIGKILL)
       - Wait for reaper to reclaim (up to reaper interval + min_idle, ~90s max)
       - Assert: job reaches `completed` status
       - Assert: upstream stages (preprocess, diarize, transcribe) each have `_done` flag set exactly once — use delivery count or message trace to confirm no re-execution
       - Assert: `align_merge_done` flag set (stage completed on retry)
       - Assert: downstream stages (escalate-reconcile, speaker-label, finalize) completed successfully
    2. **Scenario: kill diarize-worker, fan-in still works**:
       - POST job, wait until transcribe is done, diarize is mid-processing
       - Kill diarize-worker
       - Assert: job completes, `q:align-merge` enqueued exactly once (not twice despite diarize retry + transcribe already done)
    3. **Scenario: kill finalize-worker, webhook still fires**:
       - POST job with webhook_url, wait until finalize is mid-processing
       - Kill finalize-worker
       - Assert: job completes, webhook received exactly once (no double delivery on retry)
    4. **Scenario: kill gateway during held connection**:
       - POST job, wait until job reaches finalize stage (but not yet completed)
       - Kill gateway
       - Assert: job still completes (finalize pub/sub happens regardless)
       - Reconnect: GET /v1/transcriptions/{job_id} returns complete result
       - Note: held connection is lost, client gets connection error, but job is not lost
    5. **Scenario: kill preprocess-worker, fan-out still works**:
       - POST job, kill preprocess-worker mid-VAD
       - Assert: on retry, `q:diarize` and `q:transcribe-primary` each enqueued exactly once
       - Assert: no duplicate downstream work
  - Tests use `sap-testutil` for fake Redis client where possible; real Redis via testcontainers for integration assertions.
  - Docker compose additions needed (in `docker/docker-compose.yml`):
    ```yaml
    services:
      dlq-worker:
        build: ../services/dlq-worker
        restart: unless-stopped
        depends_on: [redis, postgres]

      # Add restart policies to all workers for crash recovery
      preprocess-worker:
        restart: unless-stopped
      diarize-worker:
        restart: unless-stopped
      # ... etc for all workers
    ```
- **Category**: `deep` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test --test crash_recovery` — all 5 scenarios pass. Run 3x, all pass consistently (no flake).

### Task 5: Consumer group idempotency stress test

- **WHERE**: `tests/e2e/crash_stress.rs`, `tests/e2e/fixtures/crash_harness.rs` (reuse)
- **HOW** (TDD):
  - `tests/e2e/crash_stress.rs`:
    1. **Setup**: Start pipeline with 2 replicas of each worker (simulate horizontal scaling with multiple consumers per consumer group). Modify `docker-compose.yml` to support `--scale`:
       ```bash
       docker compose up --scale preprocess-worker=2 --scale diarize-worker=2 ...  (or use deployment replicas in docker stack)
       ```
    2. **Submit 10 jobs simultaneously** via concurrent tokio tasks, each POSTing a WAV file to gateway.
    3. **Chaos loop**: Background task that every `rand(3..8)` seconds picks a random worker replica and sends SIGKILL. Docker restart policy (`unless-stopped`) brings it back; reaper reclaims its PEL messages.
    4. **Assertions** (after all 10 jobs reach terminal state or timeout at 5 minutes):
       - All 10 jobs completed successfully
       - Per-job, per-stage: each stage's `_done` flag set exactly once (no double processing)
       - Total messages enqueued to each stream = 10 (one per job) — verify by checking stream length or consumer group total pending + delivered count
       - No messages left in any consumer group PEL after all jobs complete (all ACK'd)
       - Dead-letter queue length = 0 (no messages exceeded delivery count, or at most a few if kill timing was unlucky, and those are properly handled)
       - Each job's result JSON is identical regardless of which replica processed each stage (deterministic pipeline)
    5. **Repeat**: Run entire test 3x, assert all 3 passes. If any run has a non-completing job, investigate and fix the race condition.
  - Helper additions to `crash_harness.rs`:
    ```rust
    async fn submit_jobs_concurrently(n: u32, gateway_url: &str, audio_path: &Path) -> Vec<JobResult>;
    async fn chaos_monkey(kill_interval_range: Range<u64>, service_names: &[&str]) -> JoinHandle<()>;
    async fn assert_all_jobs_complete(job_ids: &[JobId], redis: &RedisClient, timeout: Duration) -> Result<()>;
    async fn assert_stage_exactly_once_per_job(job_ids: &[JobId], stage: &str, redis: &RedisClient) -> Result<()>;
    async fn assert_pel_empty(stream: &str, redis: &RedisClient) -> Result<()>;
    ```
- **Category**: `deep` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test --test crash_stress` passes 3 consecutive runs. No test timeout; no flake.

## Acceptance Criteria

- [ ] XAUTOCLAIM reaper successfully claims stuck PEL entries and re-processes them
- [ ] Messages exceeding `max_delivery_count` (3) moved to `q:dead-letter` with full context
- [ ] All 8 stage handlers are idempotent: re-delivery of same message does NOT cause double work
- [ ] All stage handlers still enqueue their downstream stage even when short-circuiting (idempotent skip + forward)
- [ ] Fan-in exactly-once invariant holds under crash: `q:align-merge` enqueued exactly once regardless of which branch crashed
- [ ] SIGKILL of mid-job worker → job completes with only the killed stage retried
- [ ] Upstream stages NOT re-executed when a downstream stage crashes and retries
- [ ] Gateway crash during held connection doesn't lose job — job completes and result is retrievable via GET
- [ ] Finalize worker crash doesn't cause double webhook delivery
- [ ] Dead-letter entries logged at ERROR level with structured fields; Postgres job status updated to `failed`
- [ ] Stress test: 10 concurrent jobs with random worker kills → all 10 complete, no duplicates, no orphaned PEL entries
- [ ] No zombie consumer group entries after crash recovery (all PEL entries eventually ACK'd or dead-lettered)
- [ ] DLQ worker health-check responds; `docker compose ps` shows all services healthy post-recovery

## Commit Strategy

Branch: `phase-04-crash`

Atomic commits (in dependency order):

1. `feat(redis): add XAUTOCLAIM reaper with delivery count tracking and dead-letter routing`
2. `refactor(workers): add idempotency guards to all 8 stage handlers`
3. `feat(dlq-worker): add dead-letter queue consumer with failed-job status update in Postgres + Redis`
4. `test(e2e): add crash recovery test harness with SIGKILL injection for 5 scenarios`
5. `test(e2e): add consumer group idempotency stress test with chaos monkey and multi-replica scaling`
6. `chore(docker): add restart policies and dlq-worker service to docker-compose`
