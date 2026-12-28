# PR #97 merge with keyterms/prompt policy changes

- **Policy validation is centralized**: main added `validate_policy_json`, which
  deserializes `TranscribePolicy` and calls `validate()`. `qa_flag_threshold` range
  validation now lives in `TranscribePolicy::validate()` so both API request-time checks
  and worker policy checks reject invalid thresholds, while the API still resolves
  rolling-correction and compliance policy afterward.
- **Combined utterance metadata**: `Utterance` now carries both keyterm matches and QA
  fields (`agreement_score`, `flagged_for_review`, `contested_spans`), and `Transcript`
  carries warnings. ROVER consensus propagates warnings alongside thresholded voting.
- **Fixture cleanup**: merging main's keyterms changes exposed duplicate `allowed_uses`
  fields in two eval runner fixtures and an `AppState` missing `cluster` in the keyterms
  integration test; both were corrected so the merged workspace compiles and tests pass.
