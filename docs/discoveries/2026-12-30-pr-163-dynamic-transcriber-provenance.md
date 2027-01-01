# Discoveries — PR #163 DynamicTranscriber provenance race

- **Compliance-scoped provenance must come from the resolved pipeline**: `DynamicTranscriber`
  no longer keeps a shared last-resolved metadata slot. Each async transcription resolves
  the compliance-filtered `BuiltPipeline`, ensures `model_provenance` using that exact
  snapshot's models, and returns the transcript. Sync `models()`/`model_identity()` reflect
  the current ready full snapshot instead of a concurrent job's compliance subset.
- **Worker provenance fallback is only for producers that omit provenance**: the worker
  only calls `ensure_model_provenance` with unparameterized `models()` when the transcript
  has no ASR provenance yet, so a pipeline-populated private transcript cannot gain a
  third-party model from another job's `models()` call. A concurrent open/private
  compliance test verifies output provenance and the stable full model list.
