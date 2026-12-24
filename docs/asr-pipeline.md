# Multi-model ASR and ROVER reconciliation

The worker can call all three ASR model services concurrently and merge recognized words
with weighted ROVER voting.

## Models and defaults

| Model | Service | Default weight | Role |
|---|---|---:|---|
| Qwen3-ASR | `services/vllm-qwen3-asr` | `1.5` | Highest quality primary |
| Parakeet-TDT | `services/onnx-parakeet` | `1.0` | Mid-weight tertiary |
| Whisper large-v3 | `services/onnx-whisper` | `0.8` | Fast/lowest-weight secondary |

Configure URLs with `SAP_ASR_PRIMARY_URL`, `SAP_ASR_TERTIARY_URL`, and `SAP_ASR_URL`
(secondary). Weights use `SAP_ASR_PRIMARY_WEIGHT`, `SAP_ASR_TERTIARY_WEIGHT`, and
`SAP_ASR_SECONDARY_WEIGHT`. If only one model is configured it is used directly.

Qwen3-ASR is the required highest-quality model for deployments that need maximum
accuracy; Whisper remains supported but receives the lowest default voting weight.

## Voting

The transcriber runs configured models concurrently. Successful hypotheses are aligned at
the word level using normalized alphanumeric text and weighted Levenshtein alignment.
Each aligned slot sums weights per word variant; models that omit a word add their weight
to the slot's absence vote, and a word is emitted only when its support exceeds the absence
weight. Ties break toward higher confidence and then model weight. A failed model attempt
is omitted while remaining successes still produce a transcript; all models failing fails
the work attempt.

Primary ASR has no token timestamps, so its timestamps are distributed across decoded audio
duration before voting. Secondary/tertiary token timestamps are used directly.

The shared processing pipeline then runs optional diarization and snippet matching on the
merged transcript.

## Evaluation

`crates/sap-asr-eval` scores individual models and consensus on a versioned corpus, by
domain and language. See [eval/README.md](../eval/README.md) for the manifest and workflow.

## Current limits

- ROVER alignment is word-based and does not do phoneme/lattice voting.
- Primary timestamps are approximate when its words win.
- Model failures are best-effort; there is no per-model circuit breaker yet.
