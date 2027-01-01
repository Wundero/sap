# QA review threshold calibration

Consensus utterances are flagged for review when `agreement_score < qa_flag_threshold`.
The default is `0.7`; it is configurable globally and per request. This document explains
how to check and replace that default using the evaluation corpus from issue #43.

## Status

The default `0.7` is still the pre-redesign starting point. It has **not** been validated
against real model errors on the evaluation corpus yet: the corpus audio, model weights,
and GPU/model services are not available in this workspace. Treat any synthetic fixture
result as a tooling check only, not a calibrated value.

## Collect a run

Use a build containing #51's per-utterance agreement metadata, a multi-model consensus
configuration, and the acquired corpus from the #43 evaluation branch
(`eval/corpus/corpus-v1.json`, fetched per `eval/README.md`):

```bash
cargo build -p sap-asr-eval
target/debug/sap-asr-eval run \
  --corpus eval/corpus/corpus-v1.json --data-dir /srv/sap-eval \
  --models eval/models.docker.json --output /srv/sap-eval/runs/dev.json
```

Run files include `systems.consensus.<item>.chunks[].qa_utterances` with each scored
consensus utterance's text, agreement score, and review flag. Keep run files private for
restricted corpora; the calibration report contains only aggregate counts.

## Compute threshold tradeoffs

Choose a threshold on the `dev` split, not `test` or the acceptance-only `pilot-v3`
manifest:

```bash
python3 eval/tools/calibrate_qa_threshold.py \
  --corpus eval/corpus/corpus-v1.json \
  --run /srv/sap-eval/runs/dev.json \
  --split dev
```

The script aligns normalized consensus words with each human-verified reference and
attributes substitution/insertion/deletion errors to consensus utterances. For each
candidate threshold it reports flagged rate, precision, recall, F1, and captured error
words. It recommends the threshold with the best F1, breaking ties by captured error
weight and fewer flagged utterances. The report also shows the current `0.70` default so
the change can be judged. Use `--thresholds 0.6,0.65,0.7,0.75` to focus candidates and
`--json` for machine-readable output.

Once a threshold is chosen:

1. Set `SAP_QA_FLAG_THRESHOLD` (or `[worker].qa_flag_threshold`) in deployment config.
2. Update the `DEFAULT_QA_FLAG_THRESHOLD` constant in
   `crates/sap-processing/src/qa.rs` and the `0.7` defaults in server config/OpenAPI/docs.
3. Re-run `report --split test` for comparison; do not tune again on `test`.

## Tooling self-check

```bash
python3 -m unittest eval/tools/test_calibrate_qa_threshold.py
```

The unit test uses a synthetic corpus/run fixture to verify score alignment and threshold
selection; it does not measure real ASR accuracy.
