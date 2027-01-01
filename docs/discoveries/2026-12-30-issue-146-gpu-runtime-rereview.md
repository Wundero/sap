# Discoveries — issue #146 runtime re-review fixes

- **Old-snapshot contract on standalone refresh**: non-managed `refresh_if_changed`
  now computes GPU model departures by comparing `transcribe_cpp` bindings (backend,
  version, precision, checksum). Removed GPU models are unloaded immediately only when
  no previous full/filtered snapshot is still referenced; otherwise a background waiter
  holds `Weak<BuiltPipeline>` references and unloads after the last old snapshot drops,
  guarded against a newer model that reused the same id. Old snapshots with changed
  model version/precision get a clear stale-snapshot error from `GpuTranscriber`.
- **Rebuild rollback**: if a managed `load_model` rebuild fails after a
  `transcribe_cpp` model loaded during that rebuild, rollback queries supervisor health
  and unloads every GPU model newly loaded during the failed attempt, not just the
  requested key. Covered by a GPU+corrupt-native-whisper test.
- **BoundAsr forwarding**: `BoundAsr` now forwards `models`, `model_identity`,
  `supported_languages`, `transcribe_tracked`, `transcribe_output`, and streaming
  methods to its inner stage so GPU model provenance/languages are not lost behind the
  manifest binding wrapper.
