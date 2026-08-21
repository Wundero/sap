# Phase 23: Usage Metrics + OpenTelemetry Observability

**Goal**: Track usage (LLM tokens, model audio-seconds/calls, pipeline/session timing) with arbitrary caller-supplied `metadata` (JSON) and an optional `external_id`, export OTel traces/metrics/logs to a Vector sidecar, persist one usage-event record per run to Postgres for billing/analytics, and expose it via a tRPC query API + admin metrics panel.

**Dependencies**: Phases 01–22 implemented and verified. This plan runs last and instruments the *completed* system — async transcription pipeline (Phases 02–08), admin dashboard (Phase 09), containerization (Phase 10), live system (Phases 12–17, 19), TTS (Phase 20), voice agent (Phase 21).

**Estimated time**: 14–18 hours.

---

## Architectural Decisions (locked)

1. **Dual path** — OTel (traces/metrics/logs → Vector) is for *operational* observability. Billing/analytics reads from a **Postgres `usage_events` table** (one row per run: job / live-session / conversation / tts-stream), because billing + per-`external_id` outlier detection needs raw per-run granularity that aggregated OTel metrics don't preserve.
2. **Raw usage units only, no pricing** — record tokens (input raw / input cached / output), audio seconds+bytes, call counts, durations, escalation/failure counts, and `model.name`/`model.version`. A future phase applies per-model price rates to compute spend.
3. **`external_id` is optional + arbitrary**, propagated everywhere as an OTel attribute (`external.id`), a log field, and a `usage_events.external_id` column. Grouping is the only operation performed on it.
4. **`metadata` is arbitrary JSON**, flattened to `.`-separated OTel span/log attributes (e.g. `{"customer":{"tier":"gold"}}` → `customer.tier = "gold"`). Arrays/objects that can't flatten are JSON-encoded into a single attribute. Stored verbatim as JSONB in `usage_events.metadata`.
5. **Sanitization/limits are config-driven, defaults generous** (self-hosted, user-managed): `usage.metadata.max_depth`, `usage.metadata.max_keys`, `usage.metadata.max_value_length`, `usage.external_id.max_length`. Out-of-bound values are truncated/dropped, never panic.
6. **Three new crates** isolate heavy deps (respecting `unused_crate_dependencies = "warn"`):
   - `sap-core::usage` — pure domain types (`UsageContext`, `UsageAccumulator`, flatten/sanitize helpers). No OTel/sqlx deps.
   - `crates/sap-otel` (NEW) — OTel SDK init + instrument registry + OTLP exporter (env-configured).
   - `crates/sap-usage` (NEW) — sqlx `PgPool` + `UsageRecorder` writing `usage_events` rows.

---

## Metrics Inventory

### LLM tokens (from `asr-primary` vLLM — the only true LLM API)
| Metric | Type | Notes |
|---|---|---|
| `sap.llm.input_tokens` | Counter | raw input (prompt) tokens |
| `sap.llm.input_cached_tokens` | Counter | cached portion of input (vLLM `prompt_tokens_details.cached_tokens`) |
| `sap.llm.output_tokens` | Counter | completion tokens |
| `sap.llm.inference.duration_seconds` | Histogram | per model call wall-clock |

### Hosted models (STT/TTS/diarization — no token semantics)
| Metric | Type | Notes |
|---|---|---|
| `sap.model.calls` | Counter | tagged `model.name`, `model.version` |
| `sap.audio.seconds` | Counter + Histogram | audio duration processed/generated |
| `sap.audio.bytes` | Counter + Histogram | audio bytes in/out |
| `sap.model.duration_seconds` | Histogram | per model call wall-clock |

### Pipeline / session / turn timing
| Metric | Type | Notes |
|---|---|---|
| `sap.pipeline.duration_seconds` | Histogram | total run (submit→complete) |
| `sap.pipeline.stage.duration_seconds` | Histogram | per stage (tag `stage.name`) |
| `sap.pipeline.queue_wait_seconds` | Histogram | enqueue→dequeue wait (noisy-neighbour signal) |
| `sap.pipeline.escalations` | Counter | segments re-run on secondary/tertiary |
| `sap.pipeline.failures` | Counter | failed runs |
| `sap.pipeline.active_runs` | Gauge | in-flight runs (concurrency) |
| `sap.live.turns` | Counter | utterances (live + voice-agent) |

### Common attributes on every instrument
`service.name`, `run.id` (= job_id / session_id / conversation_id), `external.id` (if set), `model.name`, `model.version` (model metrics only), `stage.name` (stage metrics only), plus flattened `metadata` keys.

### Usage-event columns (Postgres)
`external_id`, `run_id`, `event_type` (`job`|`session`|`conversation`|`tts`), `metadata` (JSONB), `model_name`/`model_version` (dominant model), `input_tokens`, `input_cached_tokens`, `output_tokens`, `audio_seconds`, `audio_bytes`, `total_duration_ms`, `stage_durations` (JSONB), `queue_wait_ms`, `escalation_count`, `turn_count`, `status`, `error_message`, `created_at`.

---

## Task Dependency Graph

```
T1 (sap-core usage types + external_id/metadata on request types) ──┐
                                                                     ├── T2 (sap-otel crate)
T4 (003 migration + usage_events schema) ────────────────────────────┤
                                                                     ├── T3 (sap-usage crate)
                                                                     │
T5 (parse usage + cached tokens: Rust client + serve.py) ────────────┤
                                                                     ├── T6 (instrument workers: init + stage/model metrics)
T7 (propagate usage through queue messages → finalize rollup) ───────┤
                                                                     ├── T8 (gateway: external_id/metadata intake + span root)
T9 (live services instrumentation) ──────────────────────────────────┤
T10 (voice-agent + tts instrumentation) ─────────────────────────────┤
                                                                     │
T11 (Vector sidecar + compose/stack integration) ────────────────────┤
                                                                     │
T12 (admin: drizzle usage schema + metrics tRPC router) ─────────────┤
T13 (admin: metrics page + charts + nav) ── depends on T12 ──────────┤
                                                                     │
T14 (docs + DISCOVERIES + full gate) ────────────────────────────────┘
```

T1, T4 are the foundation. T2, T3 build on T1. T5–T10 are parallelizable instrumentation work (different services/crates). T11, T12 independent of the instrumentation ordering. T13 depends on T12. T14 is the final gate.

---

## Detailed Tasks

### Task 1: `sap-core` usage domain types + request-type extensions

- **WHERE**: `crates/sap-core/src/usage.rs` (NEW), `crates/sap-core/src/types.rs`, `crates/sap-live-core/src/types.rs`
- **HOW**:
  - `usage.rs`: define
    - `UsageContext { external_id: Option<String>, metadata: Option<serde_json::Value> }` with `serde` + `Clone` + `Default`.
    - `UsageAccumulator { input_tokens, input_cached_tokens, output_tokens, audio_seconds, audio_bytes, model_calls: BTreeMap<String, ModelUsage>, stage_durations: BTreeMap<String, Duration>, queue_wait: Duration, escalations: u64, turns: u64, status, error_message }` with `merge(&mut self, other)` (for fan-in at align-merge) and `record_llm(...)`, `record_model(...)`, `record_stage(...)` helpers.
    - `flatten_metadata(value, max_depth, max_keys, max_value_length) -> Vec<(String, String)>` — recursive flatten to `.`-joined keys; arrays become `k.0`, `k.1`; unconvertible → single `serde_json::to_string`.
    - `sanitize_metadata(...)` + `sanitize_external_id(...)` — apply config limits.
  - `types.rs`: add `external_id: Option<String>` + `metadata: Option<serde_json::Value>` to `TranscriptionRequest` (serde defaults so old clients parse unchanged).
  - `sap-live-core/src/types.rs`: add the same two fields to the session/request type that carries live-session create params (and to `Turn` if turns carry their own metadata).
  - Config: add a `UsageLimits` struct (`sap-core::config`) with the four limit keys, wired via figment with generous defaults (e.g. depth 8, keys 64, value 1024 chars, external_id 256).
- **Category**: `unspecified-high` | **Skills**: [`programming`]
- **Verify**: `cargo test -p sap-core` — flatten/sanitize unit tests (nested, arrays, over-limit truncation, empty metadata); `cargo clippy -p sap-core -- -D warnings`.

### Task 2: `sap-otel` crate — OTel SDK + instruments

- **WHERE**: `crates/sap-otel/` (NEW crate; register in root `Cargo.toml` members)
- **HOW**:
  - Dependencies: `opentelemetry`, `opentelemetry_sdk` (features `trace`,`metrics`,`logs`), `opentelemetry-otlp` (grpc-tonic + http-proto), `tracing-opentelemetry`, `opentelemetry-appender-tracing`, `opentelemetry-semantic-conventions`. **Verify exact versions + current API via Context7 / crates.io at implementation time** (opentelemetry-rust 0.3x; metrics + logs APIs changed across 0.2x).
  - `init(resource: Resource, endpoint: Option<String>) -> OTelGuard` — build `TracerProvider`, `MeterProvider`, `LoggerProvider` from env: `OTEL_SDK_DISABLED`, `OTEL_EXPORTER_OTLP_ENDPOINT` (default `http://vector:4318`), `OTEL_SERVICE_NAME`; periodic reader export. Return a guard that flushes+shuts down on drop.
  - `UsageMeter` struct exposing all instruments in the inventory, each with a `record(&self, ctx: &UsageContext, attrs: &[KeyValue])` that always injects `external.id` + `service.name`.
  - `trace_span(name, ctx) -> Span` helper that sets `external.id`, `run.id`, and flattened metadata as span attributes; `#[instrument]`-friendly.
  - Wire the `tracing-opentelemetry` layer so existing `tracing` spans become OTel spans and `external.id` appears in logs via a `tracing::field`.
  - `flatten` re-export from `sap-core::usage`.
- **Category**: `deep` | **Skills**: [`programming`]
- **Verify**: unit test with an in-memory/`OTelGuard` disabled mode; `cargo test -p sap-otel`; `cargo clippy -p sap-otel -- -D warnings`. Confirm no `unused_crate_dependencies` warnings.

### Task 3: `sap-usage` crate — sqlx pool + recorder

- **WHERE**: `crates/sap-usage/` (NEW crate; register in root `Cargo.toml`)
- **HOW**:
  - Dependencies: `sqlx` (features `runtime-tokio`, `postgres`, `chrono`, `json`), `serde`, `serde_json`, `sap-core`.
  - `PgPool` init from `DATABASE_URL` (env or config), `connect_lazy` to tolerate DB-down at boot.
  - `UsageRecorder` with `record(&self, event: UsageEvent) -> Result<()>` — a single `INSERT INTO usage_events (...)` using the event struct (derive `sqlx::FromRow` on a read-side model too, for reuse by admin/tests).
  - `UsageEvent` struct mirroring the table columns; a `from_accumulator(run_id, event_type, ctx, accumulator)` constructor.
  - Graceful degradation: on DB error, log at `warn!` + count `sap.pipeline.usage_write_failures`, never fail the pipeline.
- **Category**: `unspecified-high` | **Skills**: [`programming`]
- **Verify**: `cargo test -p sap-usage` against `docker compose up -d postgres` (record → select roundtrip); clippy clean.

### Task 4: Migration `003_usage_events.sql`

- **WHERE**: `migrations/003_usage_events.sql`
- **HOW**:
  - `CREATE TABLE IF NOT EXISTS usage_events (...)` with columns from the inventory; `BIGSERIAL` PK, `TIMESTAMPTZ DEFAULT now()`.
  - Indexes: `(external_id)`, `(run_id)`, `(created_at)`, `(event_type)`, composite `(external_id, created_at DESC)`; optional GIN on `metadata`.
  - Update `docker/docker-compose.yml` (mount already covers `migrations/*` via `docker-entrypoint-initdb.d`) and `.github/workflows/ci.yml` to apply `003` in the psql step.
  - **Note the initdb-once gotcha** (documented in DISCOVERIES): existing dev volumes won't auto-run `003`; document `psql -f migrations/003_usage_events.sql` for existing DBs, or `docker compose down -v`.
- **Category**: `quick` | **Skills**: [`programming`]
- **Verify**: fresh `docker compose up -d postgres` → `\d usage_events` shows table + indexes; CI psql step applies cleanly.

### Task 5: Parse + emit token usage (Rust client + Python serve.py)

- **WHERE**: `crates/sap-model/src/asr_primary.rs`, `services/asr-primary/serve.py`
- **HOW**:
  - `asr_primary.rs`: add `usage` + `prompt_tokens_details { cached_tokens }` fields to `ChatResponse`/`Usage` structs (serde `default` so old servers parse); surface them from `transcribe()` return value (new `TranscriptionUsage` type in `sap-model`).
  - `serve.py`: emit `prompt_tokens_details.cached_tokens` in the OpenAI `usage` (read from vLLM `RequestOutput` / `prompt_token_ids` metadata). Keep `prompt_tokens`/`completion_tokens`/`total_tokens` as-is.
  - `VllmAsrClient::transcribe` caller records `sap.llm.*` via `sap-otel` (or returns usage to caller to record — pick one; see Task 6).
- **Category**: `unspecified-high` | **Skills**: [`programming`]
- **Verify**: wiremock test asserting `ChatResponse` parses a response with/without `usage`; `serve.py` smoke test shows `cached_tokens` in JSON when vLLM reports it.

### Task 6: Instrument async workers — OTel init + stage/model metrics

- **WHERE**: `services/{preprocess-worker,diarize-worker,transcribe-worker,align-merge-worker,escalate-reconcile-worker,speaker-label-worker,finalize-worker,dlq-worker}/src/main.rs` (+ handler loop)
- **HOW**:
  - Each `main.rs`: replace/augment the `tracing_subscriber` init with `sap_otel::init(...)` (registry = existing `fmt::layer()` + `EnvFilter` + OTel trace/log layers). Read `OTEL_*` env.
  - Worker loop: open a span per message with `run.id = job_id` + `external.id`; record `sap.pipeline.queue_wait_seconds` (enqueue→dequeue delta if timestamp is in the message, else arrival time) and `sap.pipeline.stage.duration_seconds` (tag `stage.name`).
  - Model-call sites: `transcribe-worker` (VllmAsrClient → record LLM tokens), `escalate-reconcile-worker` (asr-secondary + asr-tertiary → `sap.model.calls` + `sap.audio.seconds/bytes` + `sap.model.duration_seconds`), `diarize-worker` (diarization → audio + duration). Tag `model.name`/`model.version`.
  - `finalize-worker`: record `sap.pipeline.duration_seconds` (total), `sap.pipeline.escalations`, and write the rollup `UsageEvent` via `sap-usage` (see Task 7).
  - `dlq-worker`: record `sap.pipeline.failures` on dead-letter.
- **Category**: `deep` | **Skills**: [`programming`]
- **Verify**: `cargo test --workspace`; manual run with `OTEL_SDK_DISABLED=true` (no panic) and with a stub OTLP endpoint (spans/metrics emitted); clippy clean.

### Task 7: Propagate usage through queue messages → finalize rollup

- **WHERE**: `crates/sap-queue/src/messages.rs`, `services/{preprocess-worker,diarize-worker,transcribe-worker,align-merge-worker,escalate-reconcile-worker,speaker-label-worker,finalize-worker}/src/`
- **HOW**:
  - Add `usage_context: UsageContext` + `usage: UsageAccumulator` (serde, default) to every `*Message` struct in `messages.rs`. `PreprocessMessage` carries the initial context; each worker merges its stage/model usage into `usage` and forwards.
  - Fan-in at `align-merge-worker`: `usage.merge(transcribe_usage)` + `usage.merge(diarize_usage)`.
  - `finalize-worker`: construct `UsageEvent` from the final accumulator + context, write via `sap-usage::UsageRecorder`.
  - Keep the message schema backward-compatible (serde defaults) so mixed-version deploys don't fail.
- **Category**: `deep` | **Skills**: [`programming`]
- **Verify**: e2e job (tests/e2e) asserts a `usage_events` row appears with correct `run_id` + token totals; `cargo test -p sap-queue`.

### Task 8: Gateway — external_id/metadata intake + trace root

- **WHERE**: `services/gateway/src/routes.rs`, `services/gateway/src/main.rs`
- **HOW**:
  - `create_transcription`: parse `external_id` + `metadata` from the request body (via extended `TranscriptionRequest`); sanitize via `sap-core::usage`; store in Redis job state + the initial `PreprocessMessage.usage_context`.
  - Open the root span here (trace root), set `external.id` + `run.id` + flattened metadata; set a `tracing` field so `external.id` lands in gateway logs.
  - `main.rs`: `sap_otel::init(...)`; record `sap.pipeline.active_runs` gauge up/down around job lifecycle; `sap.pipeline.duration_seconds` at completion (gateway knows submit + completion via `CompletionBridge`).
- **Category**: `unspecified-high` | **Skills**: [`programming`]
- **Verify**: `POST /v1/transcriptions` with/without `external_id`+`metadata` — response unchanged; logs + span carry `external.id`; clippy clean.

### Task 9: Instrument live services

- **WHERE**: `services/{live-gateway,asr-live-fast-en,asr-live-fallback,live-correction-worker}/`
- **HOW**:
  - Add `external_id`+`metadata` to the live-session create params (if the request type lives in `sap-live-core`); propagate on `SessionState`.
  - `live-gateway`: trace root per session (`run.id = session_id`); record `sap.live.turns` per turn, `sap.audio.seconds/bytes` per stream, per-turn latency; on session close/processing, write a `usage_events` row (`event_type='session'`).
  - `asr-live-*`: `sap_otel::init` + `sap.model.calls` / `sap.audio.*` per stream; carry `external.id` in spans.
  - `live-correction-worker`: stage timing + model metrics as per Task 6.
- **Category**: `deep` | **Skills**: [`programming`]
- **Verify**: e2e live-session test asserts session `usage_events` row + `external_id` grouping; clippy clean.

### Task 10: Instrument voice-agent + TTS

- **WHERE**: `services/{voice-agent-gateway,tts-gateway,tts-primary,tts-fallback}/`
- **HOW**:
  - Add `external_id`+`metadata` to conversation (`POST /v1/conversations`) and TTS (`POST /v1/tts/stream`) create params.
  - `voice-agent-gateway`: trace root per conversation; record `sap.live.turns` (LLM turns), LLM token metrics (the agent's LLM calls), TTS `sap.audio.seconds`; write `usage_events` row (`event_type='conversation'`) at conversation end.
  - `tts-gateway`: per-stream `sap.audio.seconds/bytes` + `sap.model.duration_seconds`; write `usage_events` row (`event_type='tts'`) at stream end/cancel.
  - `tts-primary`/`tts-fallback`: model-call metrics (`sap.model.calls`, audio, duration) tagged `model.name`/`model.version`.
- **Category**: `deep` | **Skills**: [`programming`]
- **Verify**: e2e tts + conversation tests assert usage rows; clippy clean.
- **Note**: phase 20/21 type names + entry points are NOT yet in the tree — confirm exact struct/route names against the implemented code before editing.

### Task 11: Vector sidecar + compose/stack integration

- **WHERE**: `docker/vector/vector.toml` (NEW), `docker/docker-compose.yml`, `docker/docker-stack.yml`, per-service `Dockerfile` env
- **HOW**:
  - `vector.toml`: `sources.otel_grpc` (type `opentelemetry`, grpc, `0.0.0.0:4317`) + `sources.otel_http` (`0.0.0.0:4318`); `transforms` to normalize tags (flatten metadata into fields, drop empty `external.id`); `sinks.*` blocks as **commented TODOs** with example destinations: `prometheus_remote_write`, `prometheus_exporter`, `clickhouse`, `elasticsearch`, `datadog_logs`, `console` (for local debugging). Each TODO carries a comment naming the metric/log/trace destination to fill in.
  - Compose: add `vector` service (image `timberio/vector`, ports 4317/4318, volume `./vector/vector.toml`, `depends_on` none, healthcheck via `vector top`). Set `OTEL_EXPORTER_OTLP_ENDPOINT=http://vector:4318` + `OTEL_SERVICE_NAME` on every Rust service.
  - Stack: mirror in `docker-stack.yml`.
  - Document airgapped note: Vector image must be pre-pulled (Phase 10 airgapped flow).
- **Category**: `unspecified-high` | **Skills**: [`programming`]
- **Verify**: `docker compose up vector` → `vector validate` passes; `curl localhost:4318/v1/metrics` (or a test OTLP push) is accepted; commented sinks are syntactically valid when uncommented.

### Task 12: Admin — drizzle usage schema + metrics tRPC router

- **WHERE**: `admin-packages/db/src/schema/usage.ts` (NEW), `admin-packages/db/src/schema/index.ts`, `admin-packages/api/src/routers/metrics.ts` (NEW), `admin-packages/api/src/routers/index.ts`
- **HOW**:
  - `usage.ts`: drizzle table `usage_events` mirroring migration `003`; export + register in `schema/index.ts`.
  - `metrics.ts` router (protected procedures, reuse phase-09 `protectedProcedure`):
    - `metrics.summary(input: {from,to})` → totals: runs, input/cached/output tokens, audio seconds, total duration, escalations, failures, distinct external_ids.
    - `metrics.byExternalId(input: {from,to,limit})` → `GROUP BY external_id` with token/audio/run totals + avg duration, ordered desc.
    - `metrics.timeSeries(input: {from,to,granularity:'hour'|'day',externalId?})` → `date_trunc` buckets of runs/tokens/audio.
    - `metrics.outliers(input: {from,to,metric:'tokens'|'duration'|'audio',threshold?})` → runs exceeding mean + k·σ (default k=3) or top percentile, returned with `run_id`, `external_id`, value.
    - `metrics.runDetail(input: {runId})` → single run: per-stage durations (from `stage_durations` JSONB), token breakdown, model identity, metadata.
  - Wire `metrics` into `appRouter` (phase-09 `routers/index.ts`).
- **Category**: `unspecified-high` | **Skills**: [`programming`]
- **Verify**: `bun test` for each procedure (aggregations, external-id filter, outlier threshold) against test DB; `bunx drizzle-kit push` reflects `usage_events`.

### Task 13: Admin — metrics page + charts + nav

- **WHERE**: `admin/src/app/metrics/page.tsx` (NEW), `admin/src/app/metrics/metrics.tsx` (NEW), `admin/src/components/header.tsx`
- **HOW**:
  - `page.tsx`: server component, clone the phase-09 dashboard auth-guard pattern (`auth.api.getSession` + `redirect("/login")`); render client `metrics.tsx`.
  - `metrics.tsx`: client component using `useQuery(trpc.metrics.*.queryOptions())`. Layout:
    - Date-range picker + `external_id` filter (text input + dropdown of distinct ids from `byExternalId`).
    - Charts (shadcn/ui charts — **user wires chart components via CLI separately**; this task consumes them): token usage area chart (raw/cached/output stacked, from `timeSeries`), per-external-id bar chart (`byExternalId`), latency histogram, outlier table (`outliers`).
    - Empty + loading states (skeleton).
  - `header.tsx`: add `Metrics` link to the nav array.
- **Category**: `visual-engineering` | **Skills**: [`frontend`, `visual-qa`]
- **Verify**: `playwright` screenshot with seeded test data — charts render, external-id filter narrows results, outliers highlighted; visual-qa pass.

### Task 14: Docs + DISCOVERIES + full gate

- **WHERE**: `docs/observability.md` (NEW), `docs/api.md`, `docs/deployment.md`, `DISCOVERIES.md`, root `README.md`
- **HOW**:
  - `observability.md`: metric inventory, dual-path rationale (OTel for ops / Postgres for billing), `external_id` + `metadata` semantics + flattening rules, config limits, Vector wiring + sink TODOs, usage-event schema.
  - `api.md`: document new request fields (`external_id`, `metadata`) on transcription/live-session/conversation/tts endpoints + the metrics query API.
  - `deployment.md`: Vector service, `OTEL_*` env, migration 003 application for existing volumes.
  - `DISCOVERIES.md`: initdb-once gotcha, opentelemetry-rust version/API quirks, cached-token extraction from vLLM, mixed-version message-compat note.
  - Final gate: `cargo fmt --check`, `cargo clippy --workspace -- -D warnings`, `cargo test --workspace`, `bun run test`, `bun run lint`.
- **Category**: `writing` | **Skills**: []
- **Verify**: all gates pass; `grep` cross-links resolve; docs match implemented schema.

---

## Acceptance Criteria

- [ ] `external_id` + `metadata` accepted on every run entrypoint (transcription, live-session, conversation, tts) and propagated to OTel attributes, logs, queue messages, and `usage_events`.
- [ ] `metadata` flattened to `.`-separated OTel attributes; sanitization config-driven.
- [ ] LLM token metrics recorded: input (raw), input (cached), output — parsed from `asr-primary` and no longer dropped at the Rust client.
- [ ] Model usage (audio seconds/bytes, call counts, duration) recorded for STT/TTS/diarization + voice-agent.
- [ ] Timing metrics: total run, per-stage, queue-wait, turn counts, escalations, failures, concurrency gauge.
- [ ] Every metric tagged `external.id` when provided, plus `service.name`/`model.name`/`model.version`.
- [ ] One `usage_events` row per run (job/session/conversation/tts) with token/audio/timing breakdown + JSONB metadata.
- [ ] Vector sidecar config with TODO sinks; `OTEL_*` env on all services; OTLP export working.
- [ ] Admin metrics tRPC router (global + per-external-id + time-series + outliers + run-detail) over Postgres.
- [ ] Admin metrics page with charts, external-id filter, outlier view, nav link.
- [ ] `cargo fmt`/`clippy -D warnings`/`test` + `bun test`/`lint` all green.

## Commit Strategy

Branch: `phase-23-usage-metrics`

Atomic commits:
1. `feat(sap-core): add usage context/accumulator types + external_id/metadata on requests`
2. `feat(sap-otel): OTel SDK init + instrument registry`
3. `feat(sap-usage): sqlx pool + usage-event recorder`
4. `feat(db): migration 003 usage_events + indexes`
5. `feat(asr-primary): parse usage + cached_tokens (Rust client + serve.py)`
6. `feat(workers): instrument async pipeline (stages/models/queue-wait)`
7. `feat(queue): propagate usage through messages → finalize rollup`
8. `feat(gateway): external_id/metadata intake + trace root`
9. `feat(live): instrument live-gateway + live ASR + correction`
10. `feat(voice-agent,tts): instrument conversations + tts streams`
11. `feat(docker): Vector sidecar + OTEL env + TODO sinks`
12. `feat(admin): usage drizzle schema + metrics tRPC router`
13. `feat(admin): metrics page + charts + nav`
14. `docs: observability + usage metrics`

## Risks / Assumptions

- **opentelemetry-rust API churn** (metrics/logs stabilized across 0.2x–0.3x). Verify exact versions + init API via Context7 in Task 2 before writing.
- **Phases 20–21 (TTS/voice-agent) not yet in tree** — Task 10 must confirm struct/route names against the implemented code; instrumenting stubs is explicitly out of scope until those phases land.
- **`docker-entrypoint-initdb.d` runs once** — existing dev volumes won't auto-apply `003`; documented remedy required.
- **`unused_crate_dependencies = "warn"`** — OTel/sqlx deps isolated in `sap-otel`/`sap-usage`; services depend on the shared crates, not the raw deps.
- **High-cardinality** `external.id` on OTel metrics is acceptable at self-hosted scale but is not the billing source — Postgres `usage_events` is.
