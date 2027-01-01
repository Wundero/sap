# Observability

sap instrumentations are always active. Every request, live session, queued
job/stage and model call records metrics, trace spans and a measurement event
before any optional exporter runs. Instrumentation never requires a collector:
measurements are buffered in memory and minute performance summaries are written
to Postgres by the server role.

This document and the machine-readable contract `docs/observability.json` are the
shared names, units, labels and resource attributes for the Rust server, Rust
model services and Python model services.

## Privacy and cardinality

- Metric labels never contain tenant, app, user, recording, session, job or
  content identifiers. Those would create unbounded series and leak identifiers.
  Per-tenant and per-recording figures come from the future usage ledger and
  reporting APIs.
- Traces may carry internal correlation IDs (for example `sap.job.id`), but never
  transcripts, prompts, speaker names, user references, email addresses,
  credentials or cookies.
- Labels must be declared on the metric specification. Unknown or disallowed
  keys are dropped; disallowed observations are rejected.
- The contract guard tests (`crates/sap-telemetry/src/spec.rs`,
  `services/*/tests/test_telemetry.py`) fail when a disallowed label token or
  sensitive span attribute is added or when Rust/Python names, units or resource
  attributes drift from `docs/observability.json`.

## Shared resource attributes

All processes (Rust and Python) attach:

| Attribute | Source |
|---|---|
| `service.name` | `sap-server`, `onnx-whisper`, `onnx-parakeet`, `onnx-diarization`, `vllm-qwen3-asr`, `vllm-qwen3-tts`, `torch-chatterbox` |
| `service.version` | `SAP_SERVICE_VERSION` or package version (`0.1.0` default) |
| `service.instance.id` | `SAP_SERVICE_INSTANCE_ID`, or hostname + PID |
| `service.namespace` | `sap` |
| `deployment.environment.name` | `SAP_DEPLOYMENT_ENVIRONMENT` (`default` when unset) |
| `telemetry.sdk.name` | `sap-telemetry` |
| `telemetry.sdk.language` | `rust` or `python` |

## Metric names and units

The JSON contract is authoritative; this table mirrors it. Histogram bounds are
fixed in `sap-telemetry` (`sap.model.audio.throughput` and batch size use ratio
bounds; latency uses the standard 5 ms–300 s bounds).

| Metric | Unit | Kind | Labels |
|---|---|---|---|
| `http.server.request.duration` | `s` | histogram | `http.request.method`, `http.route`, `http.response.status_code` |
| `http.server.active_requests` | `1` | updown_counter | `http.request.method`, `http.route` |
| `sap.api.requests` | `1` | counter | `http.request.method`, `http.route`, `http.response.status_code` |
| `sap.api.errors` | `1` | counter | `http.request.method`, `http.route`, `http.response.status_code` |
| `sap.api.websockets.open` | `1` | updown_counter | `sap.websocket.operation` |
| `sap.live.time_to_first_words` | `s` | histogram | `sap.live.mode` |
| `sap.live.audio_lag` | `s` | histogram | `sap.live.mode` |
| `sap.live.reconnects` | `1` | counter | `sap.websocket.operation` |
| `sap.jobs.queue.depth` | `1` | gauge | `queue`, `work_kind`, `state` |
| `sap.jobs.queue.oldest_age` | `s` | gauge | `queue`, `work_kind` |
| `sap.jobs.queue.age` | `s` | histogram | `queue`, `work_kind` |
| `sap.jobs.completed` | `1` | counter | `queue`, `work_kind` |
| `sap.jobs.failures` | `1` | counter | `queue`, `work_kind`, `error.type` |
| `sap.jobs.retries` | `1` | counter | `queue`, `work_kind` |
| `sap.worker.stage.duration` | `s` | histogram | `stage`, `status` |
| `gen_ai.client.operation.duration` | `s` | histogram | `gen_ai.operation.name`, `gen_ai.request.model`, `status`, `error.type` |
| `gen_ai.server.request.duration` | `s` | histogram | `gen_ai.operation.name`, `gen_ai.request.model`, `status`, `error.type` |
| `sap.model.audio.seconds` | `s` | counter | `gen_ai.operation.name`, `gen_ai.request.model` |
| `sap.model.audio.throughput` | `s/s` | histogram | `gen_ai.operation.name`, `gen_ai.request.model` |
| `sap.model.batch.size` | `1` | histogram | `gen_ai.operation.name`, `gen_ai.request.model` |
| `sap.model.load.duration` | `s` | histogram | `gen_ai.request.model`, `status` |
| `sap.model.errors` | `1` | counter | `gen_ai.operation.name`, `gen_ai.request.model`, `error.type` |
| `sap.model.gpu.seconds` | `s` | counter | `gen_ai.operation.name`, `gen_ai.request.model` |
| `sap.model.cpu.seconds` | `s` | counter | `gen_ai.operation.name`, `gen_ai.request.model` |
| `sap.model.gpu_memory.gb_seconds` | `GB.s` | counter | `gen_ai.operation.name`, `gen_ai.request.model` |
| `sap.model.ram.gb_seconds` | `GB.s` | counter | `gen_ai.operation.name`, `gen_ai.request.model` |
| `sap.model.queue.duration` | `s` | histogram | `gen_ai.operation.name`, `gen_ai.request.model` |
| `sap.machine.gpu.utilization` | `1` | gauge | `gpu` |
| `sap.machine.gpu.memory.used` | `By` | gauge | `gpu` |
| `sap.machine.gpu.memory.total` | `By` | gauge | `gpu` |
| `sap.machine.cpu.utilization` | `1` | gauge | — |
| `sap.machine.memory.used` | `By` | gauge | — |
| `sap.machine.disk.used` | `By` | gauge | `mount` |
| `sap.machine.disk.total` | `By` | gauge | `mount` |
| `sap.machine.network.received` | `By` | counter | `interface` |
| `sap.machine.network.transmitted` | `By` | counter | `interface` |
| `db.client.operation.duration` | `s` | histogram | `db.system`, `db.operation.name`, `status` |

Coverage in this slice:

- **API**: all routes through the HTTP middleware record server spans,
  `http.server.request.duration`, `http.server.active_requests`, and WebSocket
  open/close gauges for recording, live session, event and conversation sockets.
- **Live**: first words latency, delay behind the processed audio position and
  recording-stream reconnects.
- **Jobs**: queue depth/oldest age sampled from `work_items`, queue delay on
  claim, completed/failure/retry counters, and worker stage phase durations
  (`prepare`, `transcribe`, `postprocess`, `persist`, `track_echo`,
  `assemble_session`) with status.
- **Models**: outbound model calls record GenAI client spans/duration,
  audio seconds, throughput, batch size, errors and trace propagation. Rust and
  Python model services record GenAI server duration, audio seconds,
  throughput, batch size, load time and errors. Model services also return the
  versioned measurement contract (`docs/model-usage-contract.md`) with batch
  sizes and resource measurements; the server records those counters and parses
  the contract into the ledger.
- **Database**: key store operations (`create_job`, `get_job`, `complete`,
  `fail`) emit standard database client spans and duration histograms.
- **Model resources**: model services and in-process paths return the versioned
  usage contract (`docs/model-usage-contract.md`) and emit GPU/CPU/RAM/GPU-memory
  counters, queue duration and batch size. Shared batches divide execution time
  by audio length, tokens or characters; shared model memory is divided among
  active requests; missing GPU hardware reports zero. The server parses the
  report (including failures and streaming intervals) into the ledger through
  the measurement seam.
- **Machine**: GPU/GPU-memory/CPU/RAM/disk/network gauges and counters are
  sampled on the server and model services (missing GPU reports `gpu="none"`
  with zero values), and machine heartbeats persist stable machine ID,
  hardware, instance type and uptime for hourly attributed-plus-idle
  reconciliation. Several services sharing one GPU divide the device share
  (`SAP_GPU_DEVICE_SHARE` or `1 / active processes`).

## Tracing

Incoming W3C `traceparent`/`tracestate` headers create a server span. The active
context is carried through:

1. API middleware (`http.request.method`, `http.route`, `http.response.status_code`).
2. Jobs: `jobs.trace_parent` stores the creating trace context; workers start a
   `job <kind>` consumer span with that parent, and child `stage ...` spans cover
   each worker phase.
3. Outbound model calls: `gen_ai.*` client spans add `traceparent`, so Rust and
   Python model services continue the same trace as server spans.
4. Model services parse the header in their HTTP middleware and expose the same
   trace ID in logs/OTLP.

Spans use standard HTTP and GenAI attribute names where they exist, plus
`db.system = postgresql` and `db.operation.name` for database spans. Sensitive
attribute keys are dropped at the API boundary and never exported.

## Exporters and endpoints

Exporters are off unless configured. Export failures are isolated in background
tasks/timers and never block or fail requests.

Rust server/model services:

| Environment variable | Meaning |
|---|---|
| `SAP_OTEL_EXPORTER_OTLP_ENDPOINT` (or `OTEL_EXPORTER_OTLP_ENDPOINT`) | OTLP/HTTP base URL, e.g. `http://otel-collector:4318`; unset disables OTLP |
| `SAP_OTEL_TRACES`, `SAP_OTEL_METRICS` | Enable each OTLP signal when an endpoint is set (default true) |
| `SAP_OTEL_EXPORT_TIMEOUT_MS`, `SAP_OTEL_EXPORT_INTERVAL_MS` | Background request timeout and batch interval |
| `SAP_TELEMETRY_PROMETHEUS_BIND` | Separate Prometheus listener address, e.g. `0.0.0.0:9100`; unset disables Prometheus |
| `SAP_TELEMETRY_PROMETHEUS_TOKEN` | Optional bearer token required by the Prometheus listener |

Python model services read the same variables (plus `SAP_SERVICE_VERSION`,
`SAP_SERVICE_INSTANCE_ID`, `SAP_DEPLOYMENT_ENVIRONMENT`).

- OTLP uses OTLP/HTTP JSON to `/v1/traces` and `/v1/metrics` with the resource
  attributes above.
- Prometheus is always exposed on a separate listener, never on the public API
  listener and never in the public OpenAPI document. Metric names are sanitized
  by replacing `.`, `-` and other non-Prometheus characters with `_` (for example
  `http_server_request_duration`). Histograms emit `_bucket`, `_sum` and
  `_count`. Histogram examples are cumulative for Prometheus; OTLP keeps the
  standard non-cumulative bucket counts.
- The Prometheus listener only serves `/metrics`; missing/wrong bearer token
  returns `401`.

## Durable minute summaries

The server role flushes minute summaries to `performance_minute_summaries` every
two seconds and at shutdown. Rows are keyed by
`(replica_id, minute, metric, labels_key)` and replaced idempotently, so retries
never double count a process's observations. Queries across replicas combine
rows for the same minute/metric/labels by summing `count`, `sum` and
`bucket_counts` elementwise; bucket bounds are stored with each row so combined
percentiles are calculated from combined compatible buckets, never by averaging
percentiles. Summary persistence is independent of OTLP/Prometheus and keeps the
last ~3 hours of completed minute buckets in memory for retry before the
database is available.

Summary rows also carry `service_name`, `service_role`, `unit`, `kind`,
canonical `labels` JSON and `labels_key`, and histogram bounds. Gauge/counter
rows keep observation count, sum, min and max; histogram rows keep non-cumulative
bucket counts. Failed flushes are retried without affecting request handling.
The server role persists API, live, queue/job/stage, database, machine and
outbound model call metrics. Model-service self-observed metrics (model load
time, server-side request duration and resource counters) use the same
names/units and are exported when OTLP/Prometheus is configured; the returned
measurement contract is also parsed and persisted with work results.

## Measurement seam

`Telemetry::emit_measurement` and the `MeasurementSink` trait in
`crates/sap-telemetry/src/measurement.rs` are the single instrumentation path for
metered operations. Model calls emit `MeasurementEvent` values with operation,
model, quantity/unit, outcome, optional quality/error class, trace ID and
timestamp. The #106 usage-ledger slice can register a sink, attach tenant/app/
user/recording identity at the caller boundary (never to metric labels) and write
idempotent ledger records with work results without changing instrumentation
call sites. Sink errors are logged and never fail requests.

## Optional deployment assets

- Compose: `docker/platform-compose.yml` has an opt-in `otel-collector` and
  `prometheus` under the `telemetry` profile, with
  `docker/telemetry/otel-collector-config.yaml` and `docker/telemetry/prometheus.yml`.
  Set `SAP_OTEL_EXPORTER_OTLP_ENDPOINT=http://otel-collector:4318` and start
  with `--profile telemetry`. Everything stays off by default.
- Helm: `charts/sap/values.yaml` `telemetry` section. `telemetry.collector.enabled`
  installs an optional collector ConfigMap/Deployment/Service and points API,
  worker and model services at it; `telemetry.otlp.endpoint` points at an
  external collector; `telemetry.prometheus.enabled` configures the separate
  listener; `telemetry.dashboard.enabled` installs the sample dashboard ConfigMap.
- Sample dashboard: `charts/sap/files/grafana-dashboard.json` (same file in
  `docker/telemetry/grafana-dashboard.json`) covers API throughput/latency, open
  sockets, live latency/lag, queue depth/delay, stages, model latency/audio rate
  and failures/retries.

## Overhead

See [observability-overhead.md](observability-overhead.md) for the measurement
method and numbers.
