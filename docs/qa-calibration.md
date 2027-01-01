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
- Word confidence availability: determined by backend/model manifest capability
  (`capabilities.word_confidence` in model-registry manifests and transcriber model
  metadata), not by model name. Unavailable or missing word confidence produces
  `confidence_score: null` and reason `unknown_word_confidence`, but does **not** set
  `flagged_for_review` on its own. Flags come from known signals: language certainty,
  repetition, implausible text length, truncation warnings (`truncated_output`), or a
  known confidence score below the threshold. `[worker.confidence.models."<model>"]`
  `word_confidence_available = false` can conservatively disable confidence usage; the
  manifest capability must declare confidence before it can be used.
- Truncation warnings: when a service reports an output token-limit stop (for example
  chat `finish_reason = "length"`), the transcript carries a truncation warning and
  single-model review flags the utterance with `truncated_output`.
- Second-check speech: utterances kept only by the loudness second check after earshot
  found no speech carry `uncertain_speech_detection` and are always review-flagged,
  regardless of threshold; `review-report --thresholds` includes them as flagged samples.
- Loudness second-check thresholds (`[worker.second_check]` / `SAP_SPEECH_SECOND_CHECK_*`)
  start at Hex's defaults and are not calibrated yet; tune them only on `dev` data that
  allows `tuning`, measuring earshot-missed speech before and after and extra model time.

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
   `word_confidence_available`. Declare `capabilities.word_confidence = true` in the
   model manifest only for backends/runtimes that emit calibrated token confidence:
   Qwen3 on vLLM returns log-probabilities (true), Whisper's sherpa-onnx decoder reports
   a placeholder `1.0` (false), and shared GPU worker `transcribe-cpp` integration (#146)
   must set the flag per runtime manifest based on whether that runtime actually returns
   real token confidence rather than assuming from the model name. Manifest capability is
   authoritative; `word_confidence_available = false` can only disable it.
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

### Loudness second-check tuning blocker

The loudness second-check defaults (`raised_floor_db = -45.0`, `margin_db = 4.0`,
`min_run_ms = 300`, `loud_frame_share = 0.75`) are safe starting points from Hex, not tuned
values. A local 15-clip × 13-degradation pilot found synthetic false triggers 0/16 and no
uncovered loudness runs on that grid (all loudness runs lay inside earshot chunks; low-floor
quiet and low-SNR fan+quiet variants remain outside the raised-floor/SNR criteria). Treat
this as a tuning blocker before changing defaults or claiming recall:

- On `dev` items that allow `tuning`, measure quiet, distant, and noisy speech retained
  before vs after the second check (utterances caught, missed speech time, and false
  transcriptions on steady noise, typing, knocks, and stock-phrase hallucinations).
- Measure extra model time (`second_check_model_ms`) and skipped audio (`skipped_audio_ms`)
  distributions.
- Choose only conservative thresholds from those dev results, set `[worker.second_check]`
  or `SAP_SPEECH_SECOND_CHECK_*`, rerun `test` for comparison only, and record the manual
  run outside this repository's automated tests.
