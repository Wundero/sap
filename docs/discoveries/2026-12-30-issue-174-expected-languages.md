# Discoveries — issue #174: expected languages

- **Policy and normalization**: `expected_languages` is an optional policy list on jobs,
  sessions, recordings, and retry requests (shared `TranscribePolicy` /
  `normalize_policy_json` and OpenAPI `TranscribePolicy`/`PolicyInput`). The acceptance
  boundary accepts 1–100 known ISO 639-1/BCP 47 tags, rejects malformed, whitespace-padded,
  oversized, empty, or unknown codes with an `expected_languages` error, and canonicalizes
  each entry to its lowercase primary subtag (folding `iw`→`he`, `jw`→`jv`, `in`→`id`,
  `ji`→`yi`, `nb`→`no`, `fil`→`tl`, plus SAP's `cmn`→`zh`) and deduplicates in first-seen
  order before storing or forwarding. A non-empty single `language` hint takes precedence
  so the list is omitted from worker clips. Worker and live-session policy loads normalize
  defensively too.
- **Pinned fork format**: `[patch.crates-io]` pins `transcribe-cpp`, `transcribe-cpp-sys`,
  and `transcribe-cpp-types` to
  `anomalyco/transcribe.cpp@e5570b1e4584eacfb075d245366dc22a940e0f6e` (MIT, based on
  0.6.0). Inspecting that commit's `src/transcribe-allowed-languages.cpp` / `include/
  transcribe.h` confirms `allowed_languages` is an array of code strings whose
  `canonical()` lowercases the primary subtag, folds aliases (`iw`/`he`, `jw`/`jv`,
  `in`/`id`, `ji`/`yi`, `nb`/`no`, `fil`/`tl`), rejects NULL entries, and matches model
  codes by canonical primary subtag. The Rust capability field is
  `Capabilities::allowed_languages` (C ABI field `allowed_languages_mode`), with variants
  `Pick`/`Script`/`None`. The fork also changes Parakeet, Cohere, and Metal code, so a
  plain-0.6.0 comparison on local corpus data is still required. Recorded in
  `THIRD_PARTY_NOTICES.md` with the removal plan.
- **Per-family behaviour**: `sap-processing::expected_languages_support` maps Whisper,
  Qwen3-ASR, and Cohere (`cohere`, `cohere_asr`, `cohere_v2`) to `Pick`; Parakeet and
  Granite Speech 5 CTC (including `granite`, `granite_speech`, `granite_speech_nar`) to
  `Script`; all other families to `Unsupported`. The GPU engine trusts the loaded model's
  `Capabilities::allowed_languages` for the runtime mode and uses the architecture map
  only for the initial review threshold (Whisper 0.7, Qwen3/Cohere 0.9). Native Candle
  Whisper applies `Pick` restriction over its tokenizer language logits, records
  `allowed_mass`, and warns instead of silently ignoring the list for English-only
  checkpoints that cannot apply it. Unsupported GPU models, legacy HTTP sidecar
  transcribers, and live streaming paths append an ignored warning; no-list and
  language-hint results are unchanged.
- **Evidence and review flags**: `Transcript.language_evidence` is optional and omitted
  from JSON when absent, so no-list results are byte-compatible. Supported `Pick` runs that
  match at least one known model code record `allowed_mass`, `fallback_used`, and
  `low_score`; `Script` records evidence with `allowed_mass: null`; unsupported models,
  streaming paths, English-only ignore-warnings, and Pick models that know none of the
  listed codes omit evidence (the last runs plain auto like the fork). Chunked window,
  ROVER, and live multi-window merges keep the minimum allowed mass and OR the
  fallback/low-score flags, then reapply review flags. A low score sets existing
  `flagged_for_review = true` on utterances; when #135's richer flag reasons land, map
  `low_score` to its uncertain-language reason. The engine does not pass
  `fallback_language` to the fork because that would still force a listed language.
- **Live sessions**: live windows keep `expected_languages` across windows and shadow
  evaluation instead of synthesizing a single `language` hint when a list is effective;
  window evidence is merged conservatively and flags are reapplied to all stored utterances.
  Live streaming paths cannot carry a list, so they append a clear ignored warning.
- **Detector/router seam**: #133 and #134 are not on this branch. Detector/router
  integration should read `TranscribePolicy::effective_expected_languages()` for the
  effective list and `LanguageEvidence::low_score` to route unlisted speech to "something
  else". Until then the transcript carries the chosen listed language plus the evidence
  and review flag, and low-score review remains the visible signal.
- **SDK generation note**: `openapi-typescript` 7.13 declares a `typescript@^5.x` peer but
  this workspace catalogs TypeScript 7.1.2, whose JS API no longer exposes
  `factory.createKeywordTypeNode`; generation was run with a temporary TypeScript 5.9.3
  install. The base branch's committed `public.json` was stale and missed the `/metrics`
  operation already present in the Rust OpenAPI document; regenerating added `metrics` as
  a raw-endpoint exclusion in the server SDK contract test.
- **Tests run**: see `2026-12-30-issue-174-expected-languages-review.md` for the review-fix
  verification. No model weights or cloud services were used.
- **Manual/unverified follow-ups**: own-corpus (`tuning`-allowed `dev`) threshold tuning
  and listed/unlisted catch/false-positive measurement; real GPU/weights assertions on
  Whisper/Qwen3/Cohere/Parakeet/Granite; comparing the fork against plain 0.6.0; checking
  whether upstream accepts `allowed_languages` and deciding when to drop `[patch.crates-io]`;
  and wiring #133/#134 "something else" routing (including any future fallback-language
  selection) once those branches exist.
