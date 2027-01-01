# Discoveries — issue #147: separate live and recording scheduling

- **Roles and defaults**: `SAP_ROLES` accepts `api`, `api-only`, `live`, `correction`,
  and `recordings`. `server.roles` / `SAP_ROLES` unset means all four roles in one
  process (local use); legacy `worker` expands to `correction,recordings`, and legacy
  `api` implies `live` for compatibility (`api-only` is explicit API without live). `api`
  and `live` both
  serve HTTP/WebSocket routes so a split deployment can route live WebSockets to its own
  `live` Service; `live` is the only role that creates server-side live provisional
  transcription (`LiveSession`). A live WebSocket attach on a process without `live`
  returns `503 live transcription is not enabled on this server`.
- **Queues and priority**: uploaded recordings and retranscribes default to queue
  `recordings` priority `0`; the final pass after a live session (assembly and its
  transcription successor) defaults to `live-final` priority `2`. Explicit policy
  `queue`/`priority` still overrides. Both live and upload finish through the same
  `enqueue_session_assembly` -> `complete_assembly` -> `Transcribe` handler path; only
  the queue/priority differs. Legacy `default` queue jobs remain claimable by the
  recordings role. `Store::claim` also unions `recordings`, `live-final`, and `default`
  for old callers/tests.
- **Separate pools/limits**: `recordings` role uses `SAP_RECORDINGS_CONCURRENCY` (fallback
  `SAP_WORKER_CONCURRENCY`) and `SAP_RECORDINGS_QUEUES`; `correction` role uses
  `SAP_CORRECTION_CONCURRENCY` (fallback `SAP_ROLLING_CORRECTION_CONCURRENCY`) and a
  separate loop pool. `SAP_LIVE_MAX_SESSIONS` (default 64, 0 = unlimited) bounds active
  live WebSocket permits per process; creation and attach refuse over-limit sessions with
  `503 live capacity is full`. Permits are held by the upgraded WebSocket future and
  released on every exit path. `correction` windows are skipped when the session already
  has a final transcript or when their age exceeds `SAP_CORRECTION_MAX_AGE_MS` (default
  30s); when pending/leased windows reach `SAP_CORRECTION_MAX_PENDING` (default 64, 0 =
  unlimited) new windows are stored as `skipped` with reason `correction capacity full`
  instead of slowing live sessions. Corrections run in their own worker pool and GPU
  pipeline `DynamicTranscriber` when configured, so a recordings backlog does not claim
  correction capacity.
- **Metrics**: `WorkMetrics` emits waiting/running/skipped metrics for every class
  (`live`, `correction`, `recording`, `live_final`):
  `sap_work_waiting_seconds_sum/count{class}`,
  `sap_work_running{class}`, `sap_work_run_seconds_sum/count{class}`,
  `sap_work_skipped_total{class}`, and
  `sap_work_skipped_reason_total{class,reason}`. `sap_live_active_sessions` is the live
  permit gauge. Store-backed metrics add `sap_work_pending{queue}`,
  `sap_work_outstanding{queue}` (pending+leased for safe scaling),
  `sap_correction_pending`, and `sap_correction_running`. Live waits are measured from
  chunk receipt to provisional transcription; worker waits use `available_at` to claim.
- **Helm**: API runs `api,live` unless `live.enabled=true`, which adds a separate `live`
  Deployment/Service and removes live from API. Worker runs `recordings,correction` unless
  `correction.enabled=true`, which adds a separate `correction` Deployment. Worker and
  correction expose `/metrics` through `SAP_HEALTH_BIND`; GPU worker runs `recordings` by
  default with queues `gpu,recordings,live-final`. Each HPA accepts an optional
  `autoscaling.metrics` list (default CPU); optional `keda.enabled` renders ScaledObjects
  using each role's own Prometheus signal (`sap_live_active_sessions`,
  `sap_correction_pending+running`, `sap_work_outstanding` queue depth), with
  `minReplicaCount: 0` for recordings workers/GPU workers when their `scaleToZero` is
  true.
- **Deterministic tests (no hardware/cloud)**: `services/sap/tests/scheduling.rs` uses
  fake streaming/recording transcribers and local Postgres to prove live transcripts
  complete while a recording worker is blocked, recordings complete while live sessions
  stream, live/upload final passes produce the same transcript with live-final priority 2,
  a recording backlog does not skip ready corrections, late/capacity corrections skip with
  metrics, and `/metrics` exposes all class series plus queue/correction depths. These are
  fake load tests, not real GPU performance measurements.
- **Manual real GPU load test (not run here)**: on a GPU node with the real
  `transcribe-cpp` pipeline and `gpuWorker.enabled=true`, run a live WebSocket stream
  (target provisional text under 1s) while submitting a continuous backlog of long
  recordings to the GPU worker; record live p50/p95 delay, GPU utilization, recordings
  throughput with `SAP_ASR_BATCH_SIZE` 1 vs 4, and confirm live delay stays within target
  while recordings keep the GPU busy. Separately enable rolling correction and a recordings
  backlog, then verify correction windows complete/skip only on the documented limits and
  watch `sap_work_*`/`sap_correction_*` metrics. Do not publish speedup/delay numbers from
  fake tests.
