# Discoveries — issue #147 review fixes

- **Legacy compatibility**: `SAP_ROLES=api` and `api,worker` again include live
  processing (`api` implies `live`); `api-only` is the explicit API-without-live role and
  Helm uses it when `live.enabled=true`. Legacy `SAP_WORKER_QUEUES` / `worker.queues`
  overrides are expanded with `recordings` and `live-final` in both Rust config and Helm
  queue helpers; explicit `SAP_RECORDINGS_QUEUES` / `recordings.queues` remain
  authoritative. Helm renders the effective queue list into `SAP_WORKER_QUEUES`.
- **Priority fairness**: work claim ordering now adds waiting-age credit (1s per priority
  point, capped at 60s) ahead of the priority tie-break, so continuous `live-final`
  priority-2 work cannot starve priority-0 recordings; covered by
  `aging_prevents_priority_zero_recordings_from_starving`.
- **Correction cleanup/scope**: expired leased correction windows with exhausted attempts
  are marked `failed` before claim and excluded from pending/running counts (so capacity
  and KEDA gauges cannot be poisoned). Enqueue capacity is scoped per tenant+app, so one
  tenant's pending backlog cannot make unrelated tenants' corrections skip.
- **Live admission gating**: live WebSocket permits are acquired only when the connection
  will create a server `LiveSession` (server-draft on attach, client-draft only on
  `server_transcription`). Client-draft connections do not consume live capacity until
  requested, and capacity refusal on WebSocket attach returns `503 live capacity is full`.
  Permits are held by the stream future and released on every exit path.
- **KEDA/scaling signals**: PromQL uses `max(...)` for shared Postgres-backed gauges and
  sums per-queue maxima for total recordings outstanding, with `or vector(0)` for
  scale-from-zero. Queue terms are derived from effective configured queues; worker and
  GPU-worker ScaledObjects include correction triggers when those roles include
  correction. All role Deployments render default Prometheus scrape annotations merged
  with user `podAnnotations`, giving KEDA a consistent always-on API source.
- **Helm zero limits**: `live.maxSessions`, `correction.maxPending`, and
  `correction.maxAgeMs` use `kindIs "invalid"` checks instead of `default`, so documented
  `0` values (unlimited / disabled age skip) survive rendering and are covered by
  `scripts/check-helm-chart.sh`.
- **Metrics labels/queues**: queue names are restricted to letters, digits, `.`, `_`, and
  `-` and metric label output is escaped, so queue names cannot break Prometheus text.
- **Tests added**: WebSocket attach capacity 503 + permit release, client-draft permit
  gating, compressed WebM reconnect end-to-end (`processed_samples` equals full decode),
  retry queue/priority defaults by recording source, legacy queue expansion config tests,
  aging fairness, exhausted correction cleanup, tenant-scoped correction capacity, and
  Helm alias/zero/KEDA queue/trigger assertions.
