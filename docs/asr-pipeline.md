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
  "keyterms": ["CBT", { "keys": ["CBT", "see BT"] }],
  "find_replace": [
    { "key": "CBT", "value": "Cognitive Behavioral Therapy", "replace": true, "keys": ["see BT"] },
    { "key": "cf.", "value": "compare", "replace": false }
  ],
  "mode": "legal",
  "speaker_labels": { "customer-123": "Clinician" },
  "replace_labels_in_transcript": true,
  "channel_speakers": [
    { "speaker_ids": ["customer-123"], "speaker_labels": { "customer-123": "Channel 0" } }
  ]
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

`find_replace` rules run on the final reconciled transcript text after model
votes are merged. Matching is literal, case-insensitive, and longest-first, and each
rule supports alternate spellings through `keys`. Rules are limited to 128 entries,
128 characters per key or alternate spelling, 128 alternate spellings per entry,
512 characters per value, and 2048 characters total. A `replace: true` rule rewrites
the text and its word list consistently (merged multi-word replacements span the
first word's start time through the last word's end time; if source words cannot be
aligned with the utterance text, the word list is cleared so published words stay
consistent); `replace: false` leaves text and words untouched. Every match is reported
in the utterance `keyterms[]` with final-text character offsets, `value`, and
`replaced`, whether or not it was rewritten.

`mode` selects a static premade bundle (`pharmaceutical` or `legal`) of prompt,
keyterms, and find/replace rules. When a request also supplies its own fields, the
request prompt fully replaces the mode prompt, keyterms are merged with exact-match
deduplication (mode entries first), and request find/replace entries override a
mode entry with the same `key` in place while other mode entries pass through.
Unknown modes are rejected by generic validation errors that do not echo the supplied value,
and merged mode fields are validated against the same keyterm and find/replace limits.

Speaker policies resolve matched speaker identities from the speaker store. `speaker_labels`
maps a matched speaker's `external_id` to its output `name`, overriding `display_name`.
`replace_labels_in_transcript` defaults to `true` and rewrites spoken candidate names of
matched speakers to their resolved label using the shared text-rewriting engine; list
entries update utterance text, words, and timestamps together, ambiguous names shared by
speakers with different labels stay unchanged, and `false` disables replacement.
`channel_speakers` overrides speaker settings per channel index (falling back to top-level
settings when a field or channel entry is absent).

## Voting

The transcriber runs configured models concurrently. Successful hypotheses are aligned at
the word level using normalized alphanumeric text and weighted Levenshtein alignment.
Each aligned slot sums model weights per word variant; the highest-weight variant wins,
with confidence breaking ties. Consensus language is chosen the same way: reported
languages are tallied by model weight instead of taking the first non-empty model. A word proposed by any model is retained so consensus stays
inclusion-biased. A failed model attempt is omitted while remaining successes still
produce a transcript; all models failing fails the work attempt.

Primary ASR has no token timestamps, so its timestamps are distributed across decoded audio
duration before voting. Secondary/tertiary token timestamps are used directly.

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
- Primary timestamps are approximate when its words win.
- Model failures are best-effort; there is no per-model circuit breaker yet.
