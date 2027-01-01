# Committed accuracy baselines

Baseline artifacts are produced by `eval/tools/aggregate_baseline.py` from a
`sap-asr-eval report --json` output. The aggregate keeps model names, kinds, and
versions, hardware provenance, WER groups, diarization error rate, speaker-attributed
WER, timestamp accuracy, and the ROVER comparison against the best single model.

## Status

- `pilot-v3-measured.json` is a real measured baseline on `pilot-3` (15 test items:
  English/French/Spanish read speech, English meetings, composed mixed EN/FR/ES, and
  long English) with Qwen3-ASR-1.7B, Parakeet TDT 0.6B v3 int8, and Whisper large-v3
  int8 on an RTX 4090 (driver 620.85.01, CUDA 12.4.1) with ONNX services on the AMD
  Ryzen 9 9950X3D host. All 15 items completed. Per-group WER:
  `misc/en` 5.88% qwen3 / 8.82% parakeet / 8.82% whisper (consensus 5.88%),
  `misc/fr` 3.92% / 6.86% / 6.86% (consensus 2.94%),
  `misc/es` 3.66% for all,
  `meetings/en` 17.95% / 20.51% / 25.64% (consensus 17.95%),
  `long/en` 0% / 0% / 60% (consensus 0%),
  and `mixed/en` 100% / 0% / 100% (consensus 100%),
  `mixed/fr` 0% / 100% / 92.11% (consensus 0%),
  `mixed/es` 6.25% / 100% / 93.75% (consensus 56.25%).
  The test-split ROVER comparison is diagnostic only
  (`beats_best_single=false`: 1 better, 5 tied, 2 worse over 8 groups), so it is not a
  tuning decision. This pilot has no speaker timings/reference word times, extra
  languages, noisy/speakerphone clips, or clinical audio; those remain covered by the
  synthetic fixture and acquisition specs rather than this baseline.
- `synthetic-fixture.json` is a **hand-written synthetic fixture** built from
  `fixtures/synthetic-corpus.json` and `fixtures/synthetic-run.json`. It exercises
  every metric and shows ROVER consensus beating all three synthetic models. It is
  **not** a real model measurement, uses no real corpus audio, and must not be cited as
  an accuracy result.
- The measured Qwen key-term baseline for `eval/corpus/keyterms-v1.json` is **pending**
  the RTX 4090 measurement via `eval/models.keyterms-qwen.json`; no key-term transcript
  or metric is fabricated here. `keyterms-v1` uses placeholder audio until reviewed
  synthetic/recorded clips are generated as described in [../README.md](../README.md).
- The measured `corpus-1` RTX 4090 baseline is **pending**: it requires acquiring the
  full corpus and running model services on the RTX 4090 machine. Runs are local only
  and never run in CI.

## Producing a measured baseline

1. Acquire `eval/acquisition/corpus-v1.json` into an external data directory as
   described in [../README.md](../README.md).
2. Run the models (consensus and/or single-model runs, plus `--task diarization` for the
   diarization service) and record hardware:

   ```bash
   target/debug/sap-asr-eval run \
     --corpus eval/corpus/corpus-v1.json --data-dir /srv/sap-eval \
     --models eval/models.docker.json --output /srv/sap-eval/runs/qwen3-whisper-parakeet.json \
     --hardware "NVIDIA RTX 4090 24GB, driver <version>, CUDA <version>"

   target/debug/sap-asr-eval run \
     --corpus eval/corpus/corpus-v1.json --data-dir /srv/sap-eval \
     --models eval/models.docker.json --model qwen3 \
     --output /srv/sap-eval/runs/qwen3.json \
     --hardware "NVIDIA RTX 4090 24GB, driver <version>, CUDA <version>"

   target/debug/sap-asr-eval run \
     --corpus eval/corpus/corpus-v1.json --data-dir /srv/sap-eval \
     --models eval/models.docker.json --task diarization \
     --output /srv/sap-eval/runs/diarization.json \
     --hardware "NVIDIA RTX 4090 24GB, driver <version>, CUDA <version>"
   ```

3. Score the held-out split and aggregate it. The script refuses missing model versions
   or hardware, requires a concrete hardware description with model and runtime/driver
   versions for `measured`, and requires the ROVER summary whenever a consensus system
   is present:

   ```bash
   target/debug/sap-asr-eval report \
     --corpus eval/corpus/corpus-v1.json --data-dir /srv/sap-eval \
     --run /srv/sap-eval/runs/qwen3-whisper-parakeet.json \
     --split test --json > /srv/sap-eval/runs/baseline-report.json

   python3 eval/tools/aggregate_baseline.py \
     --report /srv/sap-eval/runs/baseline-report.json \
     --measurement-kind measured \
     --output eval/baselines/corpus-1-measured.json
   ```

4. Check `rover.beats_best_single`. Test-split reports record
   `recommendation: diagnostic_only` and are not tuning decisions; use `--split dev`
   with tuning-allowed data to get `keep_rover_default` or `reconsider_rover_default`.
   If a dev tuning report says `reconsider_rover_default`, revisit the ROVER
   default/voting policy before accepting the baseline; do not hide a consensus
   regression.

## Regenerating the synthetic fixture

```bash
cargo run -q -p sap-asr-eval -- report \
  --corpus eval/baselines/fixtures/synthetic-corpus.json \
  --run eval/baselines/fixtures/synthetic-run.json \
  --split test --json > /tmp/synthetic-report.json
python3 eval/tools/aggregate_baseline.py \
  --report /tmp/synthetic-report.json \
  --measurement-kind synthetic_fixture \
  --output eval/baselines/synthetic-fixture.json
```
