# Discoveries — issue #146 runtime/health review fixes

- **Unload wired through runtime**: `ModelPipelineRuntime::unload_model` and both managed
  and standalone manifest `refresh_if_changed` paths now call
  `GpuBackendFactory::supervisor().unload_model(...)` for removed `transcribe_cpp`
  models so the child releases VRAM and health reports the model unloaded. A managed
  runtime test drives a real fake child through `GpuBackendFactory` (load, unload,
  refresh with a version change, reload) and asserts `unload`/`load` protocol traffic.
- **Readiness/metrics testability**: health handlers now read through a
  `GpuHealthSource` abstraction; tests exercise `/ready` returning `503 gpu worker
  unhealthy` on an open circuit and `/metrics` per-model/restart/crash counters, then
  recovery to `200 ready`.
- **Cluster reporter test**: the draining reporter is testable with an injected health
  source and interval; an ephemeral local cluster test asserts local advertisement
  `draining=true` on an open circuit and `draining=false` after recovery.
- **Compliance default**: `transcribe_cpp` resolves to the local/zero-retention
  compliance default because inference is node-local in a child process.
- **Test seams**: `ModelPipelineRuntime::load_managed_for_test` accepts an injected GPU
  factory and `ModelCache` so runtime unload/refresh tests use a deterministic fake child
  and in-memory weight source without S3 or GPU hardware.
