# Issue #135 review fixes

## Findings

- **Unknown word confidence must remain visible.** Treating Whisper's placeholder `1.0` or
  missing word confidence as merely excluded from one signal still let the remaining
  default signals produce `confidence_score: Some(1.0)`. Single-model scoring now returns
  `confidence_score: None` and includes `FlagReason::UnknownWordConfidence` whenever word
  confidence is unknown. Missing word confidence alone does not set
  `flagged_for_review`; flags come from known signals (language certainty, repetition,
  implausible text length, truncation warnings, or a known confidence score below the
  threshold). ROVER keeps `Word.confidence: None` through voting and grouping instead of
  defaulting to `Some(1.0)`.
- **Pipeline builds bypassed calibration.** `ValidatedPipeline::build_with_weights` built
  its `MultiModelTranscriber` with default thresholds even though the server wrapper had
  configured calibration. `build_with_weights_and_confidence` now receives the server's
  `ConfidenceConfig`, and `ModelPipelineConfig` carries it into eager and reloaded
  snapshots.
- **Post-processing needed word-id span remapping.** Rewrites merge, remove, and change
  words while contested spans store indices, times, and text. `apply_utterance_edits` now
  maps old word ids to surviving new words, recomputes span indices/times/text, and drops
  spans whose words disappeared; when words cannot be aligned all spans are cleared.
- **Calibration lookup and reporting edge cases.** Calibration lookup is now
  case-insensitive with exact-then-longest substring matching independent of map order.
  `review-report` filters corpus then run items so the same allowed-use exclusion is not
  counted twice, and rejects unresolved external reference files without `--data-dir`.

## Validation

- Added unit/CLI tests for Whisper/all-None confidence in scoring and ROVER, per-model
  pipeline threshold application, unresolved references, strict/exclusion reporting,
  exclusion deduplication, single-model eval capture metadata, post-process span remap, and
  confidence/flag propagation through merge and speaker assignment.
- Defaults remain uncalibrated; corpus/model calibration is still manual as documented in
  `docs/qa-calibration.md`.
