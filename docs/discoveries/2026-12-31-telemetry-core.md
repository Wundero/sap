# Telemetry core discovery notes

- Always-on telemetry lives in a dependency-light `sap-telemetry` crate shared by
  the server, worker, processing clients and Rust model services. Python model
  services carry an identical stdlib-only `telemetry.py`; a test checks all three
  copies match and that both languages match `docs/observability.json`.
- Trace propagation across durability uses a `jobs.trace_parent` column captured
  from the active W3C context when a job is created. Workers start a job consumer
  span from that parent; outbound model calls and HTTP handlers continue the same
  trace. The job parent is the database `create_job` span inside the API server
  span, which is still one trace end to end.
- Durable minute summaries use replica-local rows keyed by
  `(replica_id, minute, metric, labels_key)` and replace rows idempotently, so a
  failed DB flush can be retried without double counting. Later reporting must
  combine replicas by summing counts/buckets and computing percentiles from the
  combined histogram, never by averaging per-replica percentiles.
- OTLP export is implemented as OTLP/HTTP JSON from a bounded in-memory span
  buffer and metric snapshots. Prometheus is exposed on a separate listener only
  when `SAP_TELEMETRY_PROMETHEUS_BIND` is configured and is never part of the
  public API router/OpenAPI inventory.
- Existing shared test databases can carry migration versions from other slices;
  validate this slice on a fresh database when the default `sap_test` database
  reports `Migration(VersionMismatch(..))`.
- Remaining #105 work that depends on #107's measurement contract: machine
  GPU/GPU-memory/CPU/RAM/disk/network metrics, model-service returned GPU/CPU/RAM
  measurements including failures and streaming intervals, shared batch/model
  memory attribution, machine heartbeats/reconciliation, and real batch-size
  reporting (this slice reports batch size 1 for current request-level calls).
