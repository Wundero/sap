<parameter string="true" name="content"># Phase 11: Integration Testing, Documentation, Security Review

**Goal**: Comprehensive integration tests across the full stack. Complete documentation (README, architecture, deployment, API, runbook). Security review pass. Final clippy+oxlint clean. Project ready for production deployment.

**Dependencies**: Phase 10 (containerization — full stack deployable).

---

## Detailed Tasks

### Task 1: Full-stack integration tests (14 scenarios)

- **WHERE**: `tests/integration/full_stack.rs`
- **HOW**:
  - Start full stack via docker compose (all services).
  - Test scenarios:
    1. **Basic transcription**: Submit audio → get transcript with timestamps, language detection, confidence.
    2. **Speaker diarization**: Multi-speaker audio → correct number of speakers detected.
    3. **Escalation (width=1)**: Low-confidence audio → escalated segments with primary+secondary hypotheses.
    4. **Escalation (width=2)**: Same → primary+secondary+tertiary hypotheses, ROVER-merged text.
    5. **QA flagging**: Low-agreement segments → `flagged_for_review: true`, all hypotheses retained.
    6. **Speaker labeling (in-cluster)**: Pre-enrolled speakers → correctly labeled.
    7. **Speaker labeling (external API)**: Mock API → snippets fetched + cached + matched.
    8. **Webhook delivery**: `webhook_url` set → webhook POST received with correct payload.
    9. **Held connection**: Client stays connected → receives result on same connection.
    10. **Timeout**: `max_http_wait_seconds=1`, slow job → 202 response, result retrievable via GET.
    11. **GET job status**: `GET /v1/transcriptions/{id}` → returns status → then result when complete.
    12. **Invalid audio**: Non-audio file uploaded → 400 with clear error.
    13. **Missing required fields** → 400 with validation errors.
    14. **Large file**: 100MB+ audio file → processed successfully (within timeout).
  - Each test follows TDD: write RED first, then implement fixes if needed.
  - Assert response shape matches PRD §7 JSON schema exactly.
- **Category**: `deep` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test --test full_stack` passes all 14 scenarios.

---

### Task 2: Crash recovery integration test (full stack)

- **WHERE**: `tests/integration/crash_full.rs`
- **HOW**:
  1. Deploy full stack with 2 replicas of each worker.
  2. Submit job → wait until stage 4 (align-merge) is processing.
  3. `docker kill` align-merge-worker replica 1.
  4. Assert: replica 2 picks up the PEL message, job completes.
  5. Assert Redis stage logs: only align-merge re-executed, no upstream stages.
  6. Repeat killing: gateway (during held connection), finalize-worker (before pub/sub), preprocess-worker (before fan-out).
  7. Assert all scenarios: job eventually completes, no data loss.
  8. Assert DLQ: force a stage to fail 4+ times → message goes to dead-letter queue.
- **Category**: `deep` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test --test crash_full` passes all crash scenarios.

---

### Task 3: Speaker labeling integration (all 3 tiers, 8 scenarios)

- **WHERE**: `tests/integration/speakers_full.rs`
- **HOW**:
  1. **In-cluster**: Enroll 3 speakers via enrollment endpoint. Run job with `speaker_source=in_cluster`, `speaker_ids=[...]`. Assert all 3 speakers correctly labeled in output.
  2. **Self-update**: Run another job with same speakers. Assert enrollment sample count increased.
  3. **Cap enforcement**: Fill enrollment to 20 samples. Run job. Assert cap maintained (oldest evicted).
  4. **External API**: Start mock API server (wiremock). Run job with `external_api` source. Assert speakers labeled, cache populated. Run second job → cache hit → no new API calls.
  5. **Cache TTL**: Set short TTL on mock API. Wait for expiry. Run job → API called again.
  6. **External Postgres**: Seed external Postgres with speaker snippets. Run job with `external_postgres` source + valid identifiers. Assert speakers labeled.
  7. **Identifier rejection**: Run job with malicious identifiers (`table; DROP`). Assert request rejected (400 or job fails with clear error).
  8. **No speaker_source**: Run job without any speaker config. Assert unlabeled passthrough (`SPEAKER_00`).
- **Category**: `deep` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test --test speakers_full` passes all 8 scenarios.

---

### Task 4: API contract conformance tests

- **WHERE**: `tests/integration/api_contract.rs`
- **HOW**:
  - Validate `POST /v1/transcriptions` response against PRD §7 JSON schema using `jsonschema` or `valico` crate:
    - Response must have `segments` array.
    - Each segment must have: `start`, `end`, `speaker` (`cluster_id`, `label?`, `confidence?`), `language`, `text`, `confidence`, `escalated`, `agreement_score?`, `flagged_for_review`, `hypotheses?`.
    - Optional fields correctly absent or present based on request params.
  - Validate `GET /v1/transcriptions/{id}` responses:
    - Pending → 202 + `{ status, job_id, created_at }`.
    - Complete → 200 + full result.
    - Not found → 404.
  - Validate error responses: 400 with structured error body, 413 for too-large payload, 415 for unsupported audio format.
  - Test all accepted audio formats (WAV required, MP3/FLAC optional — document which are supported).
- **Category**: `unspecified-high` | **Skills**: [`programming`, `security-review`]
- **Verify**: `cargo test --test api_contract` passes schema validation for all response types.

---

### Task 5: Architecture documentation

- **WHERE**: `README.md`, `docs/architecture.md`, `docs/deployment.md`, `docs/api.md`, `docs/development.md`
- **HOW**:

  **README.md** — Project overview:
  - Quick start: `docker compose up`.
  - Feature list: transcription, diarization, speaker labeling, escalation/reconciliation, QA scoring, webhooks.
  - Architecture diagram (ASCII or link to mermaid).
  - Tech stack summary.
  - Links to detailed docs.

  **docs/architecture.md** — Full architecture overview:
  - Pipeline flow diagram: gateway → preprocess → fan-out → fan-in → align-merge → escalate → label → finalize.
  - Component descriptions (each service, what it does, dependencies).
  - Data flow: audio bytes → shared volume → segments → Redis streams → result.
  - Redis Streams design: consumer groups, PEL, `XAUTOCLAIM`, fan-in exactly-once semantics.
  - Escalation/reconciliation design: gate logic, confidence-select, ROVER, QA scoring.
  - Speaker labeling design: 3 tiers (`in_cluster`, `external_api`, `external_postgres`), pgvector schema, self-update loop.
  - Gateway: held connection + webhook delivery semantics.

  **docs/deployment.md** — Deployment guide:
  - Prerequisites: Docker, Docker Swarm, GPU drivers, NFS for multi-node.
  - Docker Compose (dev): `docker compose up`.
  - Docker Swarm (prod): `docker stack deploy`.
  - Config management: config files location, how to change thresholds.
  - Scaling: how to `docker service scale` (manual, per PRD non-goal).
  - Monitoring: log locations, health endpoints, Redis monitoring.
  - Backup: Postgres backup strategy, Redis persistence (AOF/RDB).
  - TLS: reverse proxy (nginx/traefik) for HTTPS (out of scope for MVP stack but document).

  **docs/api.md** — API reference:
  - Full API reference: `POST /v1/transcriptions`, `GET /v1/transcriptions/{id}`.
  - Request/response schemas with examples.
  - Error codes and messages.
  - Webhook payload format.
  - Rate limiting (document "not implemented for MVP").
  - Authentication (document "not implemented for MVP, gateway expects internal/VPC access only").

  **docs/development.md** — Development guide:
  - Local setup: prerequisites (Rust, Python, Docker, bun).
  - Building: `cargo build --workspace`, `turbo build`.
  - Running tests: `cargo test`, `turbo test`, `docker compose up` for e2e.
  - Code style: `cargo fmt`, `cargo clippy`, `oxlint`, `turbo lint`.
  - Adding a new stage worker: template/guide.
  - Git workflow: branch per phase, PR to main.
  - Model weight management: `fetch-models.sh` usage.

- **Category**: `writing` | **Skills**: [`programming`]
- **Verify**: All docs reviewed; links work; commands in docs are copy-pasteable and correct.

---

### Task 6: Operations runbook

- **WHERE**: `docs/runbook.md`
- **HOW**:

  **Common operations**:
  - Deploy a new stack version: `docker stack deploy -c docker-stack.yml sap`.
  - Scale a service: `docker service scale sap_preprocess-worker=3`.
  - Rolling restart: `docker service update --force sap_gateway`.
  - View logs: `docker service logs sap_gateway` or via `journald`.
  - Check health: `docker service ls` (REPLICAS column).

  **Monitoring**:
  - Health endpoint checks: curl each service.
  - Redis monitoring: `redis-cli INFO`, check PEL sizes (`XPENDING`).
  - Stream backlog monitoring: `XLEN q:preprocess`.
  - Dead-letter queue: `XLEN q:dead-letter`, drain manually.

  **Troubleshooting**:
  - **Job stuck in pending**: check each stage's consumer group (`XINFO GROUPS`), PEL entries.
  - **Job failed**: check Postgres `jobs` table `error_message`, check `docker service logs` for the failed stage.
  - **Dead-letter entries**: `XRANGE q:dead-letter - +`, inspect job context.
  - **Redis OOM**: check `maxmemory-policy`, adjust or scale.
  - **Postgres connection issues**: check pool size, connection limits.
  - **GPU not detected**: verify `nvidia-smi` on node, `docker info | grep Runtime`.
  - **Shared volume not mounted**: check `/data/audio` on worker nodes.

  **Config changes**:
  - Edit `docker/config/{service}.toml`.
  - In Compose: `docker compose restart {service}`.
  - In Swarm: `docker config create sap_{service}_config_v{N}`, update stack, redeploy.

  **Backup/Recovery**:
  - Postgres: `pg_dump`, restore procedure.
  - Redis: AOF/RDB backup, restore procedure.
  - Model weights: backed up as part of Docker images.

- **Category**: `writing` | **Skills**: [`programming`]
- **Verify**: Runbook reviewed; all diagnostic commands tested.

---

### Task 7: Security review pass

- **WHERE**: All services (focus on `speaker-label-worker/src/external_postgres.rs`, `gateway/src/routes.rs`, `admin/server/`)
- **HOW**:
  - Run `/security-review` skill on entire codebase. Focus areas:
    1. **External Postgres identifier sanitization**: Verify `^[A-Za-z_][A-Za-z0-9_]*$` allowlist enforced; reject, do not quote. Verify parameterized bindings for user_id values. Test SQL injection vectors.
    2. **Webhook URL handling**: Verify SSRF protection (no internal URLs, no `file://`, no `localhost`). Verify URL validation.
    3. **Audio upload**: File size limits, mime type validation, path traversal prevention on shared volume writes.
    4. **Gateway API**: Input validation (all request fields), rate limiting consideration (document if absent).
    5. **Auth (admin dashboard)**: better-auth configuration review, session management, CSRF protection, password hashing.
    6. **Config file permissions**: Sensitive values (DB passwords, API keys) should be in Docker secrets, not plaintext config files.
    7. **Docker security**: No privileged containers, `USER nobody`, read-only rootfs where possible, no host network mode.
  - Fix all HIGH/CRITICAL findings. Document LOW/MEDIUM findings with justification if not fixed.
- **Category**: `deep` | **Skills**: [`security-review`]
- **Verify**: Security review report generated; all HIGH/CRITICAL fixed; remaining findings documented.

---

### Task 8: Slop removal + final lint pass

- **WHERE**: All files
- **HOW**:
  - Run `/remove-ai-slops` on all code. Key checks:
    - No `unwrap()` in production code (use `?`, `expect()` with message, or proper error handling).
    - No `as any` / `@ts-ignore` / `@ts-expect-error` in TypeScript.
    - No empty catch blocks.
    - No commented-out code.
    - No debug prints (use tracing macros).
    - Consistent error handling patterns.
    - No hardcoded secrets.
  - Run `cargo clippy --workspace -- -D warnings` — fix all warnings.
  - Run `cargo fmt --check` — ensure all code formatted.
  - Run `bun run lint` (oxlint) — fix all issues.
  - Run `bun run typecheck` — ensure no type errors.
  - Run full test suite: `cargo test --workspace && bun test` — all green.
- **Category**: `deep` | **Skills**: [`remove-ai-slops`, `programming`]
- **Verify**: `cargo clippy --workspace -- -D warnings` exits 0; `cargo fmt --check` exits 0; `bun lint` exits 0; `bun typecheck` exits 0; all tests pass.

---

## Acceptance Criteria

- [ ] All 14 integration test scenarios pass (`cargo test --test full_stack`)
- [ ] Crash recovery tests pass: all crash + recovery scenarios (`cargo test --test crash_full`)
- [ ] Speaker labeling integration tests pass: all 3 tiers, 8 scenarios (`cargo test --test speakers_full`)
- [ ] API contract conformance: all responses match PRD §7 schema (`cargo test --test api_contract`)
- [ ] `README.md` updated with project overview and quick start
- [ ] Architecture docs complete with pipeline diagrams
- [ ] Deployment docs cover Compose, Swarm, config, scaling, backup
- [ ] API docs complete with request/response examples
- [ ] Development docs cover setup, building, testing, contributing
- [ ] Operations runbook covers monitoring, troubleshooting, backup
- [ ] Security review completed; HIGH/CRITICAL findings fixed
- [ ] `cargo clippy --workspace -- -D warnings` clean
- [ ] `cargo fmt --check` clean
- [ ] `bun lint` + `bun typecheck` clean
- [ ] All tests pass: `cargo test --workspace && bun test`
- [ ] Project ready for production deployment

---

## Commit Strategy

**Branch**: `phase-11-integration`

Atomic commits (order matters):

| # | Message | Scope |
|---|---------|-------|
| 1 | `test(integration): add full-stack integration tests (14 scenarios)` | `tests/integration/full_stack.rs` |
| 2 | `test(integration): add crash recovery full-stack tests` | `tests/integration/crash_full.rs` |
| 3 | `test(integration): add speaker labeling full-stack tests (all tiers)` | `tests/integration/speakers_full.rs` |
| 4 | `test(integration): add API contract conformance tests` | `tests/integration/api_contract.rs` |
| 5 | `docs: add architecture documentation with pipeline diagrams` | `README.md`, `docs/architecture.md` |
| 6 | `docs: add deployment guide (Compose, Swarm, config, backup)` | `docs/deployment.md` |
| 7 | `docs: add API reference with request/response examples` | `docs/api.md` |
| 8 | `docs: add development setup and contribution guide` | `docs/development.md` |
| 9 | `docs: add operations runbook` | `docs/runbook.md` |
| 10 | `security: fix findings from security review pass` | Security-sensitive files (see Task 7) |
| 11 | `chore: remove AI slop, fix all clippy and oxlint warnings` | All files |
| 12 | `chore: final cargo fmt + lint pass, all tests green` | All files |

---

## Notes

- Phase 10 (containerization) must be complete before starting integration tests. Docker compose / docker stack must deploy the full stack and pass smoke tests.
- Integration tests use docker compose for setup/teardown. Consider `testcontainers` for programmatic container lifecycle in Rust integration tests where feasible.
- The security review is gating: do not ship without fixing all HIGH/CRITICAL findings.
- The slop removal pass is the last step before declaring readiness. It should not introduce behavioral changes — only mechanical cleanup.


---

## Live System Integration & Documentation (PRD: live transcripts + client SDK)

### Task 9: Live system integration tests
- **WHERE**: `tests/integration/live_full_stack.rs`
- **HOW**:
  1. Start full stack with live services via docker compose
  2. **Session lifecycle**: POST /v1/live-sessions → session created, tokens returned → WebSocket connect with access_token → session state open
  3. **Dual-tee recording**: Send chunked audio via WebSocket → verify recording file on shared volume, correctly ordered by sequence_index
  4. **Live transcription**: Send audio → receive PartialText events → final TurnEnd with complete text
  5. **Language routing**: Send audio with known language → verify correct model tier used (fast vs fallback)
  6. **Out-of-order chunks**: Send chunks with non-sequential sequence_index → verify server reorders, recording correct
  7. **Duplicate chunks**: Send same sequence_index twice → verify idempotent, no corruption
  8. **submit-for-processing (closed)**: Close session → submit-for-processing → async job created → result retrievable via GET /v1/transcriptions/{job_id}
  9. **submit-for-processing (open)**: Submit while session open → status: queued_at_close → close session → job auto-fires
  10. **Auth refresh**: Connect WebSocket with token → before expiry, POST /v1/auth/refresh → send auth_refresh over WS → session continues
  11. **Expired token**: Connect with expired token → 401
  12. **Fallback ingest**: POST chunks to fallback endpoint → verify recordings land on shared volume
  13. **Retention**: Create session, close, don't submit → wait TTL → verify recording deleted
  14. **Rolling correction**: Enable correction → send audio → verify correction events on WebSocket
- **Category**: `deep` | **Skills**: [`programming`, `debugging`]
- **Verify**: `cargo test --test live_full_stack` passes all 14 scenarios

### Task 10: Live system documentation
- **WHERE**: `docs/live-architecture.md`, `docs/live-api.md`, extend `docs/api.md`
- **HOW**:
  - `docs/live-architecture.md`: Live system overview — session model, dual-tee, turn detection, language routing (fast vs fallback), WebSocket event flow, submit-for-processing state machine, rolling correction, auth model
  - `docs/live-api.md`: Full live API reference — POST /v1/live-sessions, WebSocket protocol (all event types with JSON schemas), POST /v1/live-sessions/{id}/submit-for-processing, POST /v1/auth/refresh, POST /v1/fallback-ingest/{id}/chunks
  - Extend `docs/api.md` with live section cross-reference
  - Extend `docs/deployment.md` with live service scaling guidance
  - Extend `docs/runbook.md` with live-specific troubleshooting (WebSocket debugging, session state inspection, retention sweep monitoring)
- **Category**: `writing` | **Skills**: [`programming`]
- **Verify**: All docs reviewed; WebSocket event schemas are copy-pasteable JSON

### Updated Acceptance Criteria
- [ ] All 14 live integration test scenarios pass
- [ ] Live architecture documentation complete with diagrams
- [ ] Live API reference complete with WebSocket event schemas
- [ ] Deployment docs cover live service scaling
- [ ] Runbook covers live-specific troubleshooting

### Updated Commit Strategy (additions)
13. `test(integration): add live system full-stack integration tests (14 scenarios)`
14. `docs: add live system architecture and API documentation`
