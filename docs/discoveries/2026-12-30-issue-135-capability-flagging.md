# Issue #135 capability-based word confidence and non-blocking unknown flags

- **Word confidence availability is runtime capability, not a model-name guess.**
  `Capabilities.word_confidence` now flows from model manifests into `ModelInfo` and
  `WeightedHypothesis`; HTTP clients declare their own capability (`PrimaryHttpTranscriber`
  true, `TertiaryHttpTranscriber` true, `SecondaryHttpTranscriber` false by default) and
  `BoundAsr` stamps the manifest value onto `models()` and transcript provenance. The
  previous `whisper` substring check was removed from `ConfidenceConfig::calibration_for`.
  For #146 shared GPU `transcribe-cpp`, each runtime manifest must declare whether that
  runtime emits real token confidence rather than inheriting a model-name assumption.
- **Unknown word confidence is informational, not a flag by itself.** Single-model review
  still emits `confidence_score: null` and `flag_reasons` containing
  `unknown_word_confidence` when capability is missing or words have no confidence, but
  `flagged_for_review` is driven by known signals: language certainty, repetition,
  implausible text length, truncation warnings (`FlagReason::TruncatedOutput`, populated
  for chat `finish_reason = "length"`), or a known confidence score below threshold.
  ROVER/ReviewFlag wrappers strip placeholder confidences when the capability is false so
  output words keep `confidence: null`.
- **Review report keeps clean unknown-confidence samples informational.** Samples with
  only `unknown_word_confidence` and `flagged_for_review: false` are included in reports
  but not counted as flags; runtime-flagged no-score samples remain flagged across all
  candidate thresholds.
