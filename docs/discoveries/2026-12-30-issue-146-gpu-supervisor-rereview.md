# Discoveries — issue #146 supervisor re-review fixes

- **Explicit unload vs restartable configured models**: health tracks an
  `explicitly_unloaded` set separately from `loaded`. Only explicitly unloaded,
  unknown, or circuit-open states fail before work; a configured model whose child failed
  to restart (below the crash threshold) is allowed through `try_transcribe`, which
  spawns/loads the child again and records further crashes. Transient load errors can
  also reload a missing model into an existing shared child.
- **Unload error cleanup**: a child `Error` response to unload now clears the model from
  slot state and health (marking it unloaded with `last_error`) and stops an empty child,
  so repeated unload calls are idempotent instead of looping.
- **Load protocol errors**: initial load responses validate every requested model and the
  unexpected-response branch records model `last_error` consistently. Loading a second
  model that crashes a shared child is covered by a test showing the first model is
  reloaded and remains usable.
- **No repeated language leaks**: `GpuTranscriber` interns manifest language lists in a
  process-wide mutex cache so repeated pipeline builds reuse the same leaked static slice;
  old snapshots also reject mismatched model version/precision with a clear stale-snapshot
  error.
