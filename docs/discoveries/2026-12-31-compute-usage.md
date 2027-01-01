# Compute and machine measurement (#107)

- **Model usage contract v1** is documented in `docs/model-usage-contract.md`
  and `docs/model-usage-contract.json`. Non-streaming JSON responses carry a
  `usage` object and `x-sap-usage-contract: 1`; failures carry `{error, usage}`;
  WebSocket streams emit `{"type":"usage"}` when the client sends
  `x-sap-usage-stream: 1`; binary speech streams opt into NDJSON audio/usage
  events with the same header while keeping the unchanged binary response for
  existing clients. Rust and all three Python `telemetry.py` copies implement
  the same fields and shared tests check the JSON contract.
- **Batch, queue and memory accounting** lives in `UsageTracker` (Rust and
  Python). Active execution intervals are split across overlapping requests by
  audio seconds, tokens, characters or requests; queue wait is recorded
  separately and never included in GPU/CPU time; loaded model RAM/GPU memory is
  attributed only to active requests and idle model memory is tracked
  separately. CPU time uses thread CPU time (`/proc/thread-self/stat` /
  `time.thread_time()`), not wall time. In-process Candle, tinyasr, GPU worker
  and speakrs paths use the same tracker and emit through the measurement seam.
- **Ledger persistence** converts reported computer-resource dimensions
  (`gpu_seconds`, `gpu_memory_gb_seconds`, `cpu_seconds`, `ram_gb_seconds`,
  `machine_seconds`) into idempotent ledger rows through the measurement sink;
  audio/characters/tokens remain on the operation-specific ledger writes so
  they are never double counted. The ledger catalog now includes `diarize`,
  `machine`, `machine_seconds` and `uptime_seconds` and computer-resource
  dimensions on model operations.
- **Machine heartbeats** are stored in `machine_heartbeats` (migration 0043)
  with stable machine ID, hardware JSON, instance type, uptime and GPU share.
  `reconcile_machine_hour` computes attributed machine seconds from the ledger
  clamped to heartbeat uptime, stores `attributed + idle == uptime` in
  `machine_hour_reconciliations`, and machine metrics cover GPU utilization,
  GPU memory, CPU, RAM, root disk and network. Missing GPU reports zero with
  label `gpu="none"`.
- **Validation on the RTX 4090 host (2026-12-31):** `cargo test -p sap-telemetry
  --test nvidia_smi -- --nocapture` ran live `nvidia-smi` validation: 1 GPU
  (22.49 GB total, 2.19 GB used), CUDA event workload measured 368.429 ms GPU
  execution against 719.5 ms wall time, and two concurrent CUDA processes were
  reported by `nvidia-smi` as 2 compute processes with computed device share
  0.500. `nvidia-smi` reporting/process detection is unavailable on some hosts
  (for example bare CPU machines); the test skips only when `nvidia-smi` or
  `nvcc` is absent.
- **Limits:** service/client usage is sampled at response boundaries rather
  than by per-kernel CUPTI traces; GPU execution time for Rust ONNX services is
  configured via `SAP_MODEL_USES_GPU` (default CPU) and Python services infer
  GPU use from the loaded model device. Third-party services that return no
  usage are recorded as explicitly estimated values. Durable machine-hour rows
  currently reconcile on heartbeat/query rather than a separate backfill job.
