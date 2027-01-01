# Discoveries — issue #146 supervisor third review fixes

- **Health metadata commits only on successful load**: `ensure_model` snapshots the
  previous `ModelHealth` and `explicitly_unloaded` state before attempting a load and
  restores it on every failure path (normal error, child crash/restart, missing loaded
  response, unexpected response, spawn failure). Never-loaded failed registrations are
  removed from `HealthState` so later work reports `UnknownModel` instead of sending
  Transcribe with no model spec. `mark_models_loaded` upserts/updates version and
  precision from actual loaded models; restart reloads and old same-id snapshots stay
  consistent.
- **Active transcriber leases**: added `GpuSupervisor::lease`/`ModelLease` reference
  counting (`active_ref_count`) embedded in every `GpuTranscriber`. Old snapshots,
  filtered snapshots, and cloned transcribers (shadow evaluation) keep a model referenced
  until the last live transcriber drops, independent of snapshot Arcs.
- **Tests**: failed same-id version upgrade (both crash reload and normal load error)
  keeps old health metadata and old `GpuTranscriber` usable; never-loaded failed
  registrations are absent and return `UnknownModel`; existing crash/reload tests updated.
