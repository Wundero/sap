# Discoveries — issue #146 runtime third review fixes

- **Transcriber leases replace snapshot-Arc watching**: `GpuTranscriber` now holds a
  supervisor `ModelLease`, so every live snapshot, filtered compliance snapshot, and
  cloned/shadow transcriber keeps its departured GPU model referenced until the last
  clone drops. Deferred unloads no longer infer liveness only from old snapshot Arcs.
- **Generation + binding re-validation**: deferred unloads carry the pipeline generation
  and re-check the current pipeline's GPU bindings before unloading. If the departed id
  is bound again (for example after re-adding the same id/version/precision while an old
  snapshot is still alive), the unload is cancelled instead of tearing down the re-added
  model.
- **Build/unload serialization**: standalone and filtered GPU pipeline builds take a
  lifecycle lock shared with the deferred unload task, closing the race where a filtered
  snapshot could start building after the unload pre-check but before the child unload.
- **Tests**: added tests for re-adding a departed model while an old snapshot lives, and
  for filtered snapshots plus cloned shadow transcribers keeping the model alive until
  dropped. All runtime model-pipeline tests pass.
