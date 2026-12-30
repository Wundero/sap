# Issue #179: key-term evaluation of wrong additions

## Context

Issue #179 adds key-term evaluation to `sap-asr-eval`: term-containing clips and
distractors, three hint conditions (`none`, `own`, `long` up to 128 entries), per
model/language terms found, wrongly added terms (count and affected clip share), other
word errors, and long-list latency. It also adds optional gate slots for excessive added
terms and a synthetic EN/FR/ES corpus spec/manifest.

## Findings and decisions

- Corpus items use an optional `keyterms` block (`kind`: `term` or `distractor`).
  Distractor `terms` are hinted targets that must not appear; they are not spoken terms.
  Validation rejects empty/repeated terms, empty/repeated alternates, and oversized
  spellings using the shared `sap-domain` keyterm limits.
- Alternate spellings are accepted for both hints and scoring only when
  `KeytermEvaluationPolicy.accept_alternate_spellings` is true (models-file field or
  `--accept-alternate-spellings`). Default is false.
- The runner reuses the normal `systems` results for the `none` condition and stores only
  `own`/`long` hypotheses in `RunRecord.keyterm_results`. Resume, allowed-use filtering,
  and E2E resume all account for these extra conditions. E2E bypasses the per-recording
  WER margin for `own`/`long` scenarios because the none condition already scores WER and
  key-term report metrics compare the rest; structural checks still apply.
- `keyterm_reports` masks expected spoken terms in the reference and all known/hinted
  candidate terms in the hypothesis before DP alignment, so "other word errors" measures
  surrounding words rather than term misses or list read-back. Added terms are counted
  from the deduplicated corpus term set plus deterministic long-list padding.
- The evaluation gate's optional `keyterm_added_terms` and
  `keyterm_added_clip_share` slots read the long-list condition. A configured slot fails
  when unmeasured, rather than passing silently.
- `eval/acquisition/keyterms-v1.json` defines original synthetic EN/FR/ES scripts with
  no real patient names. `acquire_pilot.py`'s `synthetic_keyterms` adapter emits small
  deterministic tone/noise/silence WAV placeholders for wiring and supports a manually
  generated/reviewed `clips/<id>.wav` override. `eval/corpus/keyterms-v1.json` is built
  from placeholder checksums and must be re-versioned after real speech clips are
  reviewed. `eval/models.keyterms-qwen.json` is the Qwen baseline hook; the real measured
  baseline remains pending hardware/model availability.

## Review follow-ups (PR #180)

- Added-term counting now ignores accepted spellings that occur in the reference or are
  accepted spellings of the clip's own expected terms, fixing cross-language
  metformin/metformine false positives with alternate spellings enabled.
- Key-term metrics and `keyterm_added_summary` track `missing_items`/`expected_items`;
  missing long-list results fail configured gate slots and count as gate missing items.
- E2E records failed conditions per item in `e2e_failed_conditions` so passing Own/Long
  cannot clear a failed None WER check on resume.
- Rescore recomputes consensus own/long key-term results from stored per-model chunks.
- Placeholder clips use `model_generated` references plus `placeholder_audio` tags and
  are excluded from human-verified key-term metrics/gates until reviewed clips replace
  them. `keyterms-v1` now has genuine alternate expansions and separate fictional-name
  terms. Rust and Python validation enforce the shared total-character limit, duplicate
  rules, and distractor terms absent from references; long lists truncate to the shared
  total-character limit, and latency pairs by item id.

## Validation

- `cargo test -p sap-asr-eval` covers keyterm metrics, alternate policy, condition
  selection, runner/E2E conditions, allowed-use filtering, and gate failure/unmeasured
  behavior.
- `python3 -m unittest eval.tools.test_acquire_pilot` and
  `eval.tools.test_aggregate_baseline` cover the synthetic adapter, metadata validation,
  and spec/manifest language/kind/noise coverage.
