# Issue #136: word timings with an aligner stage

## What changed

- `sap-processing::Aligner` is the cross-model forced-alignment contract
  (`align(audio, language, text) -> timed text units`). `QwenForcedAlignerClient` calls the
  new `POST /v1/align` endpoint on the Qwen service; a Cohere Nano (#141) adapter can
  implement the same trait without pipeline changes.
- `AlignedTranscriber` wraps each ASR slot inside `ChunkedTranscriber`, so alignment runs on
  each 3–10 second detection chunk before ROVER voting. It only calls the aligner when an
  utterance has `estimated: true` words in a supported language, leaving real-timestamped
  models untouched. Timings are mapped onto existing word IDs by normalized alphanumeric
  text, so character-level timings from Chinese/Japanese etc. merge into each word span.
- `apply_alignment` and `normalize_word_times` clamp times inside the utterance and enforce
  monotonic non-overlapping order; post-processing calls the same normalizer after
  find/replace and filler deletion.
- `StageKind::Alignment`, `SidecarProtocol::QwenForcedAligner`, and optional
  `[pipeline.alignment]` integrate the aligner with model manifests, S3 checksum
  verification, compliance filtering (an unpermitted aligner is dropped so estimated times
  remain), and model audit records (`purpose = "alignment"`). Legacy deployments can set
  `SAP_ASR_ALIGNER_URL` / `worker.asr_aligner_url`.
- `TranscribePolicy.align_words` (default `true`) is the per-request opt-out; omitting the
  alignment stage/URL disables alignment deployment-wide.
- Failures (HTTP error, malformed response, text mismatch) keep original estimated times,
  add a transcript warning, and record a failed `alignment` provenance entry. Unsupported
  Qwen ASR languages keep `estimated: true` with no request.

## Pinned aligner weight and licence

- Checkpoint: `Qwen/Qwen3-ForcedAligner-0.6B-hf` (the Transformers-native repo matching the
  existing `Qwen3-ASR-1.7B-hf` wiring), revision
  `c07281df297b9905d24a508279258cccf987a064`.
- Licence: Apache-2.0 (commercial use allowed). No untrusted remote code: the service loads
  the local checkpoint with `local_files_only=True` and `trust_remote_code=False`, and
  `transformers` is pinned to `5.27.1` in `pyproject.toml`/`uv.lock`.
- Weight file `model.safetensors`: SHA-256
  `00568245ceca5af1991d28562a75fe1ddc9bfeb041c27fda66947ea05c47fb86`, 1,835,545,960 bytes.
  `scripts/fetch-models.sh` pins SHA-256 for all six downloaded files and the checked-in
  manifest is `config/models/qwen3-forced-aligner-0.6b.toml`.
- Qwen aligns 11 languages (`zh`, `en`, `yue`, `fr`, `de`, `it`, `ja`, `ko`, `pt`, `ru`,
  `es`). Qwen ASR's remaining languages (for example `ar`, `hi`, `nl`, `pl`, `vi`) keep
  estimates; no alternative timing source is wired on this branch.

## Deferred / manual

- Cohere Nano (#141) is not implemented on this branch. The required comparison against
  Qwen, including Spanish, and the resulting per-language choice are deferred/manual to
  #141; the shared `Aligner` trait is ready for its adapter.
- Timing accuracy against reference word times (and comparison with today's ROVER times),
  aligner latency, and extra GPU memory were not measured here: this work ran without
  downloading the large weights/datasets or cloud/GPU. Those measurements must be done
  manually with the pinned checkpoint and reference-timed corpus before claiming accuracy
  or resource numbers.
- Live previews via legacy env wiring are not aligned unless built through a pipeline;
  final worker transcripts are aligned through both paths.
