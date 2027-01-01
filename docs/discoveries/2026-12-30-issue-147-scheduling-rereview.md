# Discoveries — issue #147 re-review fixes

- **KEDA absent-series handling**: each per-queue PromQL term is now
  `(max(sap_work_outstanding{queue="..."}) or vector(0))` joined with `+` (and still
  wrapped by an outer `or vector(0)`), so a queue with no emitted series contributes zero
  instead of zeroing the whole expression. Queries are derived from effective configured
  queues and tested by `scripts/check-helm-chart.sh`; correction/live queries already
  wrapped each side.
- **Aging dominates priorities**: claim score is now
  `priority*2000 + wait_ms*(3-priority)` with FIFO tie-breaks (`available_at`, `created_at`,
  `id`). Lower-priority work ages faster, priority-0 overtakes priority-2 after roughly
  2 seconds, and sustained aged priority-2 backlog can no longer starve aged priority-0;
  fresh priority ordering is preserved (`claim_respects_queue_partition_and_priority`).
  Added `aged_priority_zero_beats_sustained_aged_priority_two_backlog`.
- **Docker health check**: `api-only` is included in the API healthcheck role case
  alongside `api` and `live`.
- **Role parsing assertions**: `scheduling::tests::roles_parse_all_legacy_and_default`
  explicitly asserts legacy `api` enables live and `api-only` does not.
- **Docs**: queues/retention explains the aging formula and queue-name constraints;
  Kubernetes docs explain per-term `or vector(0)`, effective Helm queue defaults, and
  scrape topology; deployment docs document GPU/worker Helm defaults and legacy queue
  expansion.
