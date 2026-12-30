# Issue #147 — Separate live and recording scheduling Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give live text, corrections, and recordings separate roles, queues, priority classes, worker pools, limits, and metrics while keeping one-process-all-roles local operation and a shared final pass.

**Architecture:** `sap-server` parses `SAP_ROLES` into `api`, `live`, `correction`, and `recordings` (legacy `worker` = `correction,recordings`; unset = all four). Live text stays inline in the HTTP/WS server but only when the `live` role is enabled, with its own admission limit. Corrections keep their durable table but run in their own role pool, skip windows that are too old/final/capacity-blocked, and emit skipped metrics. Recordings claim from priority queues (`live-final` priority 2, `recordings` priority 0) in their own role pool. A shared scheduling module owns roles, admission counters, and Prometheus metrics for waiting/running/skipped per work class; `sap_store` supplies queue depths and correction counts for scaling signals.

**Tech Stack:** Rust/Axum/Tokio/sqlx/Postgres; Helm/Kubernetes (HPA/KEDA optional); no cloud dependency.

**Spec:** Issue #147 body (`gh issue view 147`).

## Global Constraints

- Work only on branch `issue/147-scheduling` in `/home/sam/repos/sap/worktrees/issue/147-scheduling`; base PR on `issue/144-gpu-batching`.
- No fake real-hardware measurements; deterministic/fake load tests in CI; document real GPU load-test procedure as manual.
- Keep shared core steps once: live and uploaded audio both use the same session assembly -> transcription job path; only queue/priority differs.
- Live text never waits behind recordings; recordings are never starved by live work; recording backlog never causes correction skips; corrections ahead of recordings.
- Refuse live clearly when capacity is full; skip corrections clearly when full/too late.
- Do not run workspace-wide `cargo fmt --check`; format/test/clippy touched packages.
- Record findings in a new `docs/discoveries/2026-12-30-issue-147-scheduling.md`.
- Commit atomically, push, open PR against `issue/144-gpu-batching` with `Refs #147`.

## Review Focus

- Live capacity permit is released on every WebSocket exit path (normal close, error, shutdown) and never leaks; concurrent attach at the limit returns a clear 503.
- Correction capacity skip advances the session's accumulated correction state (no infinite retry on next turn) and stores a `skipped` window with a reason.
- Old/late correction windows are skipped before decoding audio or calling the model, and metrics count them; a window whose session has a final transcript is skipped too.
- Legacy queue `default` and existing `worker` role keep working for upgrades and old jobs; live-final jobs keep priority after assembly successor creation.
- Waiting-time metrics do not panic or go negative for retried/future `available_at`; queue depth metrics include zero-safe output and all roles render in Helm only when enabled.

---
### Task 1: Store queue routing, priorities, queue depths, correction limits

**Files:**
- Modify: `crates/sap-domain/src/recording.rs`
- Modify: `crates/sap-store/src/lib.rs`
- Modify: `crates/sap-store/src/recordings.rs`
- Modify: `crates/sap-store/src/corrections.rs`
- Test: `crates/sap-store/src/lib.rs` tests, `services/sap/tests/rolling_correction.rs`

**Interfaces:**
- `sap_domain::{QUEUE_RECORDINGS, QUEUE_LIVE_FINAL, RecordingSource::queue_priority}` returns `("recordings",0)` for upload and `("live-final",2)` for live.
- `Store::claim` claims the standard queues (`recordings`, `live-final`, `default`), `claim_from` unchanged.
- `Store::work_queue_depths() -> Result<BTreeMap<String,i64>, StoreError>` returns pending counts by queue; `Store::correction_window_counts() -> Result<CorrectionWindowCounts, StoreError>` returns pending and running counts.
- `Claim` gains `queue: String` and `wait: Duration`.
- `CorrectionWindowRecord` gains `age_ms: i64`; `Store::skip_correction_window(id, worker, reason)` marks a leased window skipped; `Store::record_live_turns_limited(owner, session, utterances, max_pending: Option<usize>) -> Result<CorrectionEnqueueOutcome, StoreError>` with `windows: Vec<Uuid>` and `skipped: usize`.

- [ ] **Step 1: Write failing store/domain tests**
  - `live_final_assembly_uses_high_priority_queue_and_upload_uses_recordings`: create live recording session with a chunk and `close_session`, assert job/work queue `live-final` priority 2; create upload recording session, assert `recordings` priority 0; claim both with a recordings worker configured queues `["recordings","live-final"]` and assert live-final first; complete assembly and assert successor transcribe inherits queue/priority.
  - `queue_depths_and_correction_counts_report_pending_work`: enqueue jobs/window, assert maps/counts.
  - `correction_capacity_limit_skips_new_windows`: `record_live_turns_limited(..., Some(1))` returns one skipped window and stores a skipped row.
  - `correction_skip_reason_and_age_recorded`: claim window after updating `created_at`, assert `age_ms` and `skip_correction_window` sets status skipped.
- [ ] **Step 2: Run tests** `TEST_DATABASE_URL=postgres://sap:sap@localhost:5432/sap_test cargo test -p sap-store` and confirm failures.
- [ ] **Step 3: Implement minimal domain/store changes**
  - Add queue constants/`queue_priority`; derive assembly/retranscribe defaults from recording source when policy does not set queue/priority; keep policy overrides.
  - Add `Claim.queue`, `Claim.wait` from SQL `RETURNING w.queue` and `GREATEST(0, EXTRACT(EPOCH FROM (now() - w.available_at)))`.
  - Add queue depth and correction count queries; add `CorrectionWindowCounts`.
  - Add age to correction claim SQL; add `skip_correction_window`, `record_live_turns_limited` with skipped insert when at capacity; existing `record_live_turns` delegates with `None`.
- [ ] **Step 4: Run store tests** and fix compile/callers.
- [ ] **Step 5: Commit** `feat(store): route recording work into priority queues and bound corrections`.

### Task 2: Scheduling roles, admission, and metrics module

**Files:**
- Create: `services/sap/src/scheduling.rs`
- Modify: `services/sap/src/lib.rs`
- Modify: `services/sap/src/config.rs`
- Test: module tests in `services/sap/src/scheduling.rs` and config helper tests in `config.rs`

**Interfaces:**
- `Roles { api, live, correction, recordings }`, `Roles::parse(&[String])`, `Roles::default_all()`, `Roles::http()`, `Roles::worker()`; `worker` alias expands to correction+recordings; unset defaults all four.
- `WorkClass { Live, Correction, Recording, LiveFinal }` with `as_str`, `from_queue`.
- `WorkMetrics`: `record_wait`, `start_run() -> RunGuard`, `record_skip(class, reason)`, `prometheus_text()`; `SchedulingState` holds `roles`, `live_enabled`, live admission `limit/active`, correction limits (`max_age_ms`, `max_pending`), and `metrics`; methods `try_acquire_live()`, `live_available()`, `live_active_sessions()`, `record_live_capacity_refusal()`, `prometheus_text()`.
- `Config` gains `roles: Roles`, `live: bool`, `correction: bool`, `recordings: bool` (existing `api` = api||live HTTP listener, `worker` = correction||recordings), `live_max_sessions: usize` (default 64, env `SAP_LIVE_MAX_SESSIONS`, file `[live] max_sessions`), `recordings_concurrency`, `recordings_queues` (default `["recordings","live-final","default"]`), `correction_max_pending` (default 64, env `SAP_CORRECTION_MAX_PENDING`), `correction_max_age_ms` (default 30000, env `SAP_CORRECTION_MAX_AGE_MS`), keeping legacy env/file aliases.

- [ ] **Step 1: Write failing unit tests** for role parsing/default/legacy aliases/error on unknown or empty; metrics text contains waiting/running/skipped for all four classes and reasons; live admission limit refuses and permit drop frees; `WorkClass::from_queue` mappings.
- [ ] **Step 2: Run** `cargo test -p sap-server scheduling` and confirm failure (module missing).
- [ ] **Step 3: Implement scheduling.rs and config parsing/validation**
- [ ] **Step 4: Run tests** `cargo test -p sap-server scheduling` and config tests.
- [ ] **Step 5: Commit** `feat(server): define scheduling roles, limits, and work metrics`.

### Task 3: Wire roles, metrics, and admission into server runtime

**Files:**
- Modify: `services/sap/src/main.rs`, `worker.rs`, `correction.rs`, `session.rs`, `recording_stream.rs`, `recordings.rs`, `api.rs`, `health.rs`
- Modify: `services/sap/tests/*` AppState literals (add `scheduling: Default::default()`)
- Modify: `crates/sap-e2e/src/scenario.rs` worker queues
- Test: existing tests + new unit tests

**Interfaces:**
- `AppState.scheduling: Arc<SchedulingState>`.
- `worker::run_with_scheduling` / `run_session_assembly_with_scheduling` accept scheduling and record wait/run by queue class; old `run`/`run_session_assembly` delegate with default scheduling and standard queues.
- `CorrectionHandler::process_next_with(limits)` and `correction::run_scheduled(..., scheduling, shutdown)` skip too-old/final windows with metrics and track wait/run/skipped; old `process_next` delegates defaults.
- `health::router_with_scheduling(pipeline, Option<Arc<SchedulingState>>, Option<Store>, shutdown)` appends scheduling metrics and DB queue/correction depths to `/metrics`; API `/metrics` does same.
- `LiveAdmission` permit held by live WebSocket stream; creation checks capacity when local live enabled and returns `503` with `live capacity is full`; disabled live role on live WS returns clear unavailable; `record_live_turns_limited` uses correction max pending and counts skipped.

- [ ] **Step 1: Write failing tests** for capacity refusal status/message (API tests), correction too-late/capacity skip with fake transcriber, worker metrics/prometheus presence, health metrics includes scheduling and pending counts.
- [ ] **Step 2: Implement wiring**
  - Parse config in main; spawn recordings pools and correction pools independently; require worker key for worker roles; correction uses DynamicTranscriber when pipeline runtime configured.
  - Add scheduling metrics around worker handlers, live publish, correction process.
  - Add health/API metrics composition.
- [ ] **Step 3: Run touched package tests and clippy**.
- [ ] **Step 4: Commit** `feat(server): run live, correction, and recording roles with separate limits and metrics`.

### Task 4: Deterministic/fake scheduling load tests

**Files:**
- Create: `services/sap/tests/scheduling.rs`
- Test: `services/sap/tests/rolling_correction.rs` additions

**Interfaces:** none new; exercises production paths with fake transcribers and local Postgres.

- [ ] **Step 1: Write failing tests**
  - `live_transcript_completes_while_recording_backlog_is_active`: fake streaming live transcriber + blocked fake recording worker; live WS transcript arrives before recording fake is released and within deterministic target.
  - `records_complete_while_live_sessions_stream`: multiple streaming live sessions plus recording job; recording completes.
  - `recording_backlog_never_skips_ready_correction`: recording backlog pending, correction window processed and completed; capacity skip and too-late skip also covered.
  - `live_and_upload_share_final_transcription_path`: same WAV through live final and upload final with same fake transcriber produces same transcript; live final queued `live-final` priority 2, upload `recordings` priority 0.
- [ ] **Step 2: Run tests** with `TEST_DATABASE_URL`, confirm fail before final wiring if applicable, pass after.
- [ ] **Step 3: Commit** `test(scheduling): cover priority, capacity, and fake load behavior`.

### Task 5: Helm role scaling signals, docs, discovery

**Files:**
- Modify: `charts/sap/values.yaml`, `templates/_helpers.tpl`, `deployment-api.yaml`, `deployment-worker.yaml`, `deployment-gpu-worker.yaml`, `hpa-api.yaml`, `hpa-worker.yaml`, `examples/eks-values.yaml`, `scripts/check-helm-chart.sh`
- Create: `charts/sap/templates/deployment-live.yaml`, `service-live.yaml`, `deployment-correction.yaml`, `hpa-live.yaml`, `hpa-correction.yaml`, `hpa-gpu-worker.yaml`, `keda-scaledobjects.yaml`
- Create: `docs/discoveries/2026-12-30-issue-147-scheduling.md`
- Modify: `docs/platform-kubernetes.md`, `docs/platform-configuration.md`, `docs/platform-deployment.md`, `docs/queues-and-retention.md`
- Test: render chart with `helm` if available plus update/extend `scripts/check-helm-chart.sh`.

**Interfaces:**
- `api` default roles include live unless `live.enabled=true`; `live` optional deployment/service with its own HPA/custom signal; `worker` roles `recordings` (+`correction` unless correction deployment enabled) with health port for `/metrics`; `correction` optional deployment; `gpuWorker` roles `/metrics`; all HPA support `.autoscaling.metrics` override; optional `keda.enabled` ScaledObjects with recordings minReplicaCount 0 and Prometheus triggers (`sap_work_pending`, `sap_correction_pending`, `sap_live_active_sessions`).
- Discovery documents shared vs split code, metrics names, deterministic tests, and manual real GPU load procedure.

- [ ] **Step 1: Update chart/templates/values/check script**
- [ ] **Step 2: Run** `scripts/check-helm-chart.sh` if helm exists; otherwise validate templates manually and report.
- [ ] **Step 3: Write discovery and docs**
- [ ] **Step 4: Format/test/clippy touched packages; commit** `feat(deploy): scale scheduling roles and document scheduling operations`.
- [ ] **Step 5: Push and open PR** against `issue/144-gpu-batching` with `Refs #147`.
