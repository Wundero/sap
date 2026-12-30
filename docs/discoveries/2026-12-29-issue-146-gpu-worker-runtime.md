# Discoveries — issue #146: GPU worker runtime integration

- **Precision is additive**: `precision` is an optional manifest/binding field for
  existing backends so legacy manifests and audit records stay valid. The new
  `backend = "transcribe_cpp"` additionally requires `precision`, a `.gguf` weight
  filename, and `gpu_memory_mb > 0`; it defaults to local/zero-retention compliance like
  other node-local backends. Audit records carry `parameters.precision` so records name
  exact model id, version, checksum, and precision without changing the Postgres audit
  schema or hash-chain fields.
- **Startup fit check**: worker-role pipeline loads sum `gpu_memory_mb` across every
  `transcribe_cpp` binding and compare against `gpu_worker.gpu_memory_mb` /
  `SAP_GPU_MEMORY_MB`, otherwise detected GPU memory from `sap-cluster` hardware
  detection. Missing detection fails with a message listing models and required MiB;
  API-only processes skip the worker preflight. Reloads run the same check before
  swapping snapshots.
- **Child lifecycle**: `sap gpu-child` is a subcommand of the same binary (feature
  `gpu-transcribe`); `main` selects it before config/DB startup so the child owns no
  queue or port. `ModelPipelineRuntime::shutdown_gpu` shuts children down after worker
  drain. The shared factory keeps one supervisor across pipeline snapshot reloads, so
  rebuilding the same model version reuses the loaded child.
- **Health/metrics/placement**: `GpuHealthSnapshot::prometheus_text` renders per-model
  readiness and global crash/restart/request counters. `/ready` returns 503 when models
  are configured and the circuit is open; `/metrics` is public like `/health`. Worker
  roles can opt into a health listener via `SAP_HEALTH_BIND`. When clustering is enabled
  a one-second monitor sets the local cluster advertisement `draining = true` while the
  circuit is open so placement and session routing move to other nodes.
- **Known limitation**: cluster-managed `unload_model` does not yet unload a model from
  the shared GPU child (the protocol has load/replace only), so a node's child can retain
  a previously loaded model until restart; dynamic model eviction is follow-up work.
  `transcribe-cpp` 0.6.0 still serializes compute per model and has no scoring API.
