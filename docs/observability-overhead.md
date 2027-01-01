# Telemetry overhead

Measurement date: 2026-12-31

Command:

```bash
cargo run --release -p sap-telemetry --example benchmark
```

Environment: Linux x86_64 dev container, Rust release build, local Postgres not
involved in the microbenchmark. The benchmark compares plain request handling
against the same Axum router wrapped with `track_http_request` (always-on span +
HTTP metrics), and measures direct metric/span recording cost. Exporters were
off; the exporter isolation test covers a slow/failing collector.

Observed results (one run, indicative not a hard bound):

| Path | Result |
|---|---|
| baseline loop | 0.3 ns/iteration |
| direct histogram record | 409 ns/observation |
| span start + 2 attrs + end | 1,139 ns/span |
| Axum `/health` request, plain | 293 ns/request |
| Axum `/health` request, instrumented | 3,201 ns/request |

The instrumented request path adds roughly 2.9 µs per request in this build
(recording, span buffer, task-local trace context and one histogram update).
Recording never performs network or database I/O; an unreachable or slow
collector does not add latency to request code. The durable summary flush runs
in its own task every two seconds. Model calls additionally add a small
serialization/HTTP cost inherent to the model API, not to telemetry.

What is not covered: this is not a full load-test of a recorded multipart upload
or long transcription; production overhead should be re-measured against a real
workload and collector. The `sap-telemetry` exporter test verifies that recording
200 observations/spans against a collector that hangs for 5 seconds still
completes in under 500 ms.
