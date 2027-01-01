# Issue #135 review follow-up

- **BoundAsr owns pipeline model identity.** Declarative stages are wrapped in `BoundAsr`,
  but it previously delegated no `models()` and left inner placeholder provenance in place
  (`unknown` for native Candle and default `whisper-large-v3` for sidecar ONNX). It now
  reports `ModelInfo` from the binding id/version and stamps binding id/version ASR
  provenance on transcripts, so calibration keyed by manifest id applies through the real
  pipeline path.
- **`review-report` keeps runtime unknown-confidence flags.** Samples with only
  `flag_reasons: ["unknown_word_confidence"]` and no numeric score are now included, and
  candidate threshold metrics treat runtime-flagged no-score samples as flagged at every
  threshold instead of dropping or counting them as unflagged.
