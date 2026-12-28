# Keyterm biasing and per-request prompts (issue #44)

- **Policy JSON carries biasing fields**: `TranscribePolicy` now has `keyterms`
  (`string | { keys: string[] }` entries) and `prompt`. Jobs, sessions, recordings,
  conversations, and recording retries persist them inside their existing JSONB policy;
  APIs validate shape and limits at create time and the worker validates again. Limits are
  128 keyterms, 128 characters per spelling, 2048 total keyterm characters, and a 512
  character prompt. Validation errors never echo raw keyterm or prompt text because they
  are patient data.
- **Only primary ASR biases**: Qwen3-ASR receives the prompt as its own sibling text item
  and expanded keyterms as `Use these key terms for guidance: ...`; the Python service
  joins non-language/non-instruction text items into the processor's `prompt` context
  (capped at 4096 characters) instead of leaving it empty. Whisper and Parakeet do not
  support biasing: they ignore the fields and append model-labelled notes to
  `Transcript.warnings`, which are propagated through chunking, ROVER, the pipeline, live
  provisional transcripts, and stored final transcripts. Warnings and logs never contain
  prompt/keyterm values.
- **Matches are per-utterance metadata**: keyterm detection runs as a post-processing pass
  (worker after reconciliation and live session per window, never inside a model decode).
  `Utterance.keyterms` carries `{ key, value, start_index, end_index, confidence, replaced }`
  with character offsets into the utterance text (end exclusive); a group's canonical key
  is its longest spelling and cleanups recompute rather than append. The shared
  `sap_processing::text::process` span engine is ported from the pre-redesign stack so
  find/replace, filler, and name-replacement issues can reuse the same offsets.
- **SDK generation environment**: `openapi-typescript` 7.13 crashes at startup with the
  repository's TypeScript 7.1.2 (`ts.factory` undefined). `api-types.ts` was regenerated
  using TypeScript 5.9.3 for that step; `generate-zod.mjs` and `generate-generated.mjs`
  work unchanged. Re-check this when upgrading SDK tooling.
- **Real-weight validation**: `tests/test_real_weights.py` is opt-in via
  `SAP_QWEN3_ASR_MODEL_PATH` and skipped in normal CI. Run against the pinned Qwen3-ASR
  1.7B `-hf` weights on an RTX 4090 with an espeak-ng fixture, the baseline transcribed
  "Start rivaroxaban 25 milligrams twice daily." while keyterm guidance produced "Start
  brivaracetam 25 milligrams twice daily."; the unspoken guidance terms carbamazepine and
  phenytoin were not inserted. Request validation, annotation, warning propagation, and
  context forwarding remain covered by the default unit and smoke suites.
