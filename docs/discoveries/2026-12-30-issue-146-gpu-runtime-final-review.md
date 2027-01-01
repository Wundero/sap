# Discoveries — issue #146 runtime final review fixes

- **Standalone failed-build rollback**: `refresh_if_changed` now snapshots GPU health and
  weights before building. If a later ASR/diarization stage fails after a GPU model
  loaded, same-id upgrades are restored via `GpuBackendFactory::ensure_binding(old_spec)`
  so the previous snapshot remains valid, and newly loaded GPU models are unloaded to
  release VRAM. Tests cover both paths with a deliberately invalid trailing Whisper
  archive.
- **Deferred unload coordination and retries**: deferred unload tasks no longer hold the
  `gpu_lifecycle` write lock across child unload/restart awaits. They mark a model as
  unloading under the write lock, release it, and reacquire it only for revalidation;
  builds poll the unloading marker before starting. Failed unloads are requeued with
  bounded backoff (25ms to 2s) instead of being dropped, and a shutdown watch channel
  cancels pending/sleeping retries when `shutdown_gpu` runs. Added a shutdown-cancellation
  test.
- **Managed eviction coordinates with leases**: managed `unload_model` and refresh swap
  the pipeline snapshot first, then wait for the last live `GpuTranscriber` lease before
  unloading the child model. Active snapshots are never unloaded underneath in-flight
  work, and tests assert both managed unload and managed refresh block on a held snapshot
  until it drops.
