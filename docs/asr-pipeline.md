# Multi-model ASR and ROVER reconciliation

The worker can call all three ASR model services concurrently and merge recognized words
with weighted ROVER voting.

## Models and defaults

| Model | Service | Default weight | Role |
|---|---|---:|---|
| Qwen3-ASR | `services/vllm-qwen3-asr` | `1.0` | Multilingual primary |
| Parakeet-TDT | `services/onnx-parakeet` | `1.0` | Fast English/European tertiary |
| Whisper large-v3 | `services/onnx-whisper` | `0.8` | Lowest-weight secondary |

Configure URLs with `SAP_ASR_PRIMARY_URL`, `SAP_ASR_TERTIARY_URL`, and `SAP_ASR_URL`
(secondary). Weights use `SAP_ASR_PRIMARY_WEIGHT`, `SAP_ASR_TERTIARY_WEIGHT`, and
`SAP_ASR_SECONDARY_WEIGHT`. If only one model is configured it is used directly.

Qwen3-ASR and Parakeet-TDT have comparable public benchmark results: Qwen3-1.7B reports
4.90 FLEURS and 8.55 MLS (Qwen model card), while Parakeet v3 reports 4.48 average FLEURS
across English/Spanish/French and 1.93 LibriSpeech-clean (NVIDIA model card). Whisper
large-v3 reports 5.27 FLEURS, 8.62 MLS, and 10.77 CommonVoice in the Qwen comparison table,
so it receives the lower 0.8 weight. The weights are starting points and should be tuned
on a development corpus.

## Keyterms and prompts

A processing policy (on jobs, sessions, recordings, and retry requests) may include:

```json
{
  "prompt": "A clinical intake conversation.",
  "keyterms": ["CBT", { "keys": ["CBT", "see BT"] }]
}
```

`prompt` is a short scene-setting description (at most 512 characters). `keyterms`
are correct spellings, optionally grouped as alternate spellings of one term: at most
128 entries, 128 characters per spelling, and 2048 characters total. Qwen3-ASR
receives the prompt and expanded keyterm guidance as chat context; it is the only
configured model with contextual biasing. Whisper and Parakeet ignore both fields and
report that in the transcript's `warnings` array (for example `secondary ASR does not
support prompts; prompt ignored`). Every detected keyterm spelling is returned per
utterance in `keyterms[]` with canonical `key`, `value`, character `start_index` /
`end_index`, `confidence`, and `replaced: false`. Prompt, keyterms, and generated
guidance are patient data and are never logged.

## Voting

The transcriber runs configured models concurrently. Successful hypotheses are aligned at
the word level using normalized alphanumeric text and weighted Levenshtein alignment.
Each aligned slot sums model weights per word variant; the highest-weight variant wins,
with confidence breaking ties. Consensus language is chosen the same way: reported
languages are tallied by model weight instead of taking the first non-empty model. A word proposed by any model is retained so consensus stays
inclusion-biased. A failed model attempt is omitted while remaining successes still
produce a transcript; all models failing fails the work attempt.

Primary ASR has no token timestamps, so its timestamps are distributed across decoded audio
duration and marked `estimated: true` before voting. Secondary/tertiary token timestamps are
used directly and marked `estimated: false`. Consensus takes a word's timing from a
real-timestamped vote in the slot whenever one exists, even if another model won the text
vote. Words with only estimated timings are placed between their neighbouring timed words
(or the audio bounds at the edges), and final word times are clamped to stay monotonic and
non-overlapping.

Qwen3 returns generated token log-probabilities, which are converted to per-word confidence.
Parakeet returns token log-probabilities through sherpa-onnx and converts them per token.
The sherpa-onnx Whisper decoder does not expose log-probabilities, so Whisper tokens fall
back to confidence 1.0. Confidence breaks equal-weight voting ties; model weights remain
the primary ranking signal because confidence calibration differs between model families.

The shared processing pipeline decodes encoded input once to 16 kHz mono WAV and shares it
with ASR and optional diarization; workers decode once when speaker matching is configured
and reuse that borrowed canonical WAV for ASR, diarization, and speaker embedding clips.
Long recordings still hold one full decoded WAV in memory plus a transient request/clip
copy (~2x decoded size, ~700 MB for 3 hours at 16 kHz mono PCM16).

## Resumable stages

Workers persist intermediate stage results in Postgres keyed by job, stage, and window
index, together with the audio metadata, effective policy, and model identities that
produced them. Each completed bounded ASR window is saved before the next window starts,
so a retry skips windows that already have a matching saved result and resumes from the
first missing one. Completed diarization turns are saved too, so retries of diarization or
speaker matching do not call ASR again. Saved results whose audio, policy, or model
identity differs are ignored and replaced. Saves are fenced by the work item lease token,
so a worker that lost its lease cannot overwrite newer results. Intermediate stage rows are
deleted with their job under the normal retention policy.

## Evaluation

`crates/sap-asr-eval` scores individual models and consensus on a versioned corpus, by
domain and language. See [eval/README.md](../eval/README.md) for the manifest and workflow.

## Current limits

- ROVER alignment is word-based and does not do phoneme/lattice voting.
- Primary-only words and transcripts still carry estimated timings; there is no forced
  aligner to refine them against the audio.
- Model failures are best-effort; there is no per-model circuit breaker yet.
