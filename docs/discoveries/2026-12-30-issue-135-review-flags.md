# Issue #135 single-model review flags

## Non-obvious findings

- **Single-model paths bypass ROVER.** `sap-server` and `ValidatedPipeline` use a single
  configured ASR transcriber directly, and ROVER previously returned `agreement_score:
  None`, `flagged_for_review: false` for one contributing model. Issue #135 needed review
  scoring on both paths: ROVER's single-survivor branch now emits `confidence_score`, and
  a `ReviewFlagTranscriber` wrapper scores direct single-model worker/eval output while
  skipping already-scored ROVER utterances.
- **Whisper confidence is a placeholder.** The current Whisper service reports `1.0` when
  log-probabilities are unavailable. The calibration config treats any model name
  containing `whisper` as `word_confidence_available = false` (unless explicitly
  overridden), so its placeholder confidence is unknown rather than certain. Missing
  `Word.confidence` values are excluded rather than defaulted to `1.0`.
- **Uncertain word spans reuse `contested_spans`.** Single-model low-confidence and
  repeated-word runs are marked with the existing `TranscriptContestedSpan` shape; for
  single-model spans `margin` is mean word confidence. This keeps chunk merging, speaker
  splitting, SDK schemas, and API consumers on one span contract.
- **Eval captures model output before chunking.** Scoring single-model eval runs inside the
  per-model wrapper so `qa_utterances` include `confidence_score` and `flag_reasons` for
  saved single-model systems; consensus still captures ROVER metadata.
- **Calibration report enforces the shared allowed-use check.** The new
  `sap-asr-eval review-report --thresholds` command requires the `dev` split and filters
  both corpus and run items for `tuning` via the shared helpers; without `--thresholds`
  it reports saved flags under `evaluation`. The older Python agreement calibration tool
  remains separate for consensus threshold analysis.

## Validation and limits

- Unit tests cover domain legacy defaults, per-model calibration validation, missing and
  Whisper confidence, repetition, text-length plausibility, request threshold overrides,
  wrapper scoring, capture serialization, allowed-use/dev enforcement, and per-language
  catch/false-positive metrics.
- Default thresholds are reasonable starting points only; no real corpus/model tuning was
  run because corpus audio, model weights, and GPU services are unavailable in this
  workspace. Manual calibration steps are documented in `docs/qa-calibration.md`.
- Dynamic model-pipeline multi-slot ROVER still uses the default agreement threshold; the
  server wraps pipeline output with configured review calibration for single-model output,
  but per-model config is not threaded into `ValidatedPipeline::build` multi-slot voting.
