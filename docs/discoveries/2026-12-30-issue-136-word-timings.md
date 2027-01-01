# Issue #136: word timings aligner foundation (partial, blocked on #141/#146)

## What changed

- `sap-processing::Aligner` is the model-agnostic forced-alignment contract
  (`align(audio, language, text) -> timed text units`). `AlignerRouter` selects the first
  configured aligner whose declared languages cover an utterance (per-language/multi-aligner
  routing) and serializes calls with a shared concurrency permit (default 1). A future
  Qwen/Cohere Nano adapter can implement the trait without pipeline redesign.
- `AlignedTranscriber` wraps each ASR slot inside `ChunkedTranscriber`, before ROVER voting
  and chunk joining. It only calls an aligner when an utterance has `estimated: true` words
  in a supported language, leaving timed models untouched. Timings map onto existing word
  IDs by normalized alphanumeric text, so character-level units merge into each word span.
- `apply_alignment` and `normalize_word_times` clamp times inside the utterance and enforce
  monotonic non-overlapping order; post-processing applies the same normalizer after
  find/replace and filler deletion.
- `StageKind::Alignment` plus optional ordered `[[pipeline.alignment]]` slots integrate
  alignment manifests with checksum/weight preparation, compliance filtering (unpermitted
  slots are dropped and estimates remain), and model audit records (`purpose = "alignment"`).
  No built-in sidecar/native aligner adapter exists on this branch.
- `TranscribePolicy.align_words` (default `true`) is the per-request opt-out.
- Failures and timing/text mismatches keep original estimated times, add a generic
  sanitized warning (partial vs total failure), and record failed `alignment` provenance
  with a generic error summary. Internal errors and caller text are not echoed.
- OpenAPI and both TypeScript SDKs include `ModelPurpose::Alignment` and `align_words`.

## Architecture ruling / removed work

Per review, all Qwen Python service work was removed because #146 removes
`services/vllm-qwen3-asr` in favour of one Rust GPU worker with no Python. Removed:
`/v1/align` endpoint, Python aligner loader/tests/dependency changes, Python weight fetch
pinning, Compose/env defaults pointing at vLLM, the Qwen aligner manifest, and legacy
`SAP_ASR_ALIGNER_URL` / `worker.asr_aligner_url` wiring. There is no legacy unaudited
alignment path; alignment models are only resolved through audited pipeline manifests and
registered backend factories.

## Blocked / deferred

- Concrete aligner adapters are blocked until #141/#146 add alignment-capable shared Rust
  worker support. No fake Qwen or Cohere concrete adapter is implemented here, so Qwen
  segments continue to carry `estimated: true` on this branch.
- Cohere Nano (#141) comparison, including Spanish, and the per-language Qwen-vs-Cohere
  choice remain deferred/manual until both adapters can be built behind `Aligner`.
- Timing accuracy against reference word times (and comparison with today's ROVER times),
  aligner latency, and extra GPU memory were not measured here; large weights/datasets,
  GPU, and cloud services were not used. These are manual follow-ups with the eventual
  shared worker adapters.
- `AlignedTranscriber::supports_source` is `false` because alignment needs local audio
  bytes, so storage-source transcription is bypassed when aligners are configured.
