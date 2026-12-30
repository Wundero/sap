# QA review threshold calibration

Review flags are computed from multi-model agreement (`agreement_score`) and, when only
one model contributed, a single-model confidence score (`confidence_score`). Both compare
against an effective review threshold. This document explains how to calibrate them with
the evaluation corpus from issue #43.

## Status

The defaults are **unvalidated starting points**, not measured tuning results. The corpus
audio, model weights, and GPU/model services are not available in this workspace, so no
real catch-rate or threshold measurement has been run. Any synthetic fixture result is a
tooling check only. Do not record invented thresholds or corpus measurements as calibrated
values.

Current defaults:

- Global review threshold: `0.7` (`SAP_QA_FLAG_THRESHOLD` / `worker.qa_flag_threshold`),
  overridable per request with `policy.qa_flag_threshold`.
- Single-model word confidence: low below `0.6`, mean confidence signal.
- Single-model language confidence: low below `0.6`; missing language certainty is unknown.
- Repetition: flagged above `0.35` of words belonging to repeated adjacent n-grams.
- Text length: plausible between `0.5` and `25.0` non-whitespace characters per second
  (ignored for utterances shorter than 500 ms).
- Word confidence availability: enabled for Qwen3-ASR and Parakeet-TDT; Whisper's
  placeholder `1.0` and all-missing word confidence are treated as unknown, producing
  `confidence_score: null`, `flagged_for_review: true`, and reason
  `unknown_word_confidence` rather than a certain numeric score. Override
  `word_confidence_available` only if a model exposes real confidence values.

## Collect a run

Use a build containing per-utterance review metadata, the acquired corpus from the #43
evaluation branch (`eval/corpus/corpus-v1.json`, fetched per `eval/README.md`), and the
model configuration to measure:

```bash
cargo build -p sap-asr-eval
target/debug/sap-asr-eval run \
  --corpus eval/corpus/corpus-v1.json --data-dir /srv/sap-eval \
  --models eval/models.docker.json --output /srv/sap-eval/runs/dev.json
```

Single-model runs use `--model <name>` and record that model's per-utterance
`confidence_score`, `flag_reasons`, and `flagged_for_review` alongside agreement runs.
Run files include `systems.<system>.<item>.chunks[].qa_utterances` with utterance text,
language, agreement score, confidence score, flag reasons, and review flag. Keep run files
private for restricted corpora; reports contain only aggregate counts.

## Choose a threshold

Data may choose weights, thresholds, or other settings only when it both allows `tuning`
and belongs to the `dev` split. `sap-asr-eval review-report` defaults to `--split dev`;
when `--thresholds` is supplied it enforces the shared allowed-use helpers by filtering
corpus and run items for `tuning`, rejecting any split other than `dev`, and refusing an
empty result. Without `--thresholds` it filters for `evaluation` allowed use and reports
saved flags. Never use `test` or the acceptance-only `pilot-v3` manifest to choose
defaults; `--strict` fails instead of excluding disallowed items.

The older Python `calibrate_qa_threshold.py` agreement script predates the Rust shared
allowed-use helpers and does not itself enforce tuning permissions; run it only on a
`dev` corpus you have verified allows `tuning`, or prefer `review-report`.

### Agreement threshold (existing ROVER flags)

The older agreement calibration script aligns normalized consensus words with each
human-verified reference and attributes substitution/insertion/deletion errors to
utterances:

```bash
python3 eval/tools/calibrate_qa_threshold.py \
  --corpus eval/corpus/corpus-v1.json \
  --run /srv/sap-eval/runs/dev.json \
  --split dev
```

It reports flagged rate, precision, recall, F1, and captured error words for candidate
thresholds. Use `--thresholds 0.6,0.65,0.7,0.75` to focus candidates and `--json` for
machine-readable output.

### Single-model thresholds and comparison by language

Use `review-report` (default `--split dev`) to compare today's agreement flags with
single-model confidence flags and candidate confidence thresholds, by language and
overall:

```bash
target/debug/sap-asr-eval review-report \
  --corpus eval/corpus/corpus-v1.json \
  --data-dir /srv/sap-eval \
  --run /srv/sap-eval/runs/dev.json \
  --split dev \
  --thresholds 0.5,0.6,0.7,0.8
```

For each language and the whole split it reports flagged utterances, how many errorful
utterances are caught, total errorful utterances, correct utterances flagged, false-positive
rate over correct utterances, and error-word capture. `--json` emits the same data for
scripting. Run without `--thresholds` on `test` to measure saved flags with `evaluation`
allowed use only:

```bash
target/debug/sap-asr-eval review-report \
  --corpus eval/corpus/corpus-v1.json --data-dir /srv/sap-eval \
  --run /srv/sap-eval/runs/test.json --split test
```

Calibrate each model separately because Qwen, Parakeet, and Whisper confidence scales
differ. Run single-model evaluations per model, then choose settings only from `dev`
`tuning`-allowed data and record the candidate threshold grid and resulting metrics.

## Apply a chosen threshold

1. Set `SAP_QA_FLAG_THRESHOLD` (or `[worker].qa_flag_threshold`) for the global default.
2. Set per-model calibration under `[worker.confidence.models."<model>"]` in the server
   config for model-specific thresholds and signal limits:
   `threshold`, `low_word_confidence`, `low_language_confidence`,
   `max_repetition_ratio`, `min_chars_per_second`, `max_chars_per_second`, and
   `word_confidence_available`. Do not enable word confidence for Whisper unless the
   serving library starts exposing real log-probabilities.
3. Update the defaults in `crates/sap-processing/src/qa.rs`, server config, OpenAPI, and
   docs when a calibrated value replaces a starting point.
4. Requests can still override the threshold per job/session/recording with
   `policy.qa_flag_threshold` in `[0, 1]`.
5. Re-run `review-report --split test` for comparison only; do not tune again on `test`.

## Tooling self-check

```bash
cargo test -p sap-asr-eval review::tests
python3 -m unittest eval/tools/test_calibrate_qa_threshold.py
```

The tests use synthetic corpus/run fixtures to verify score alignment, threshold
selection, per-language flag comparison, and Rust `review-report` allowed-use/dev
enforcement; they do not measure real ASR accuracy.

## Manual calibration checklist

These steps require corpus audio, model weights, and model services outside this workspace
and were not run here:

- Acquire `corpus-v1` and run `dev` evaluations for each single ASR model and consensus.
- Verify the dev corpus items permit `tuning` and are in `dev` (the tool enforces this).
- Run `review-report --split dev --thresholds ...` per model to compare agreement vs
  confidence catch rate, false-positive rate, and error-word capture by language.
- Choose and apply per-model thresholds; re-run on `test` only for comparison.
- Measure without cloud or extra dataset downloads; keep restricted run files private.
