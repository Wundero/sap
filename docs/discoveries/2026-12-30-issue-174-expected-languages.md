# Discoveries — issue #174: expected languages

- **Policy and precedence**: `expected_languages` is an optional policy list on jobs,
  sessions, recordings, and retry requests (shared `TranscribePolicy` /
  `validate_policy_json` and OpenAPI `TranscribePolicy`/`PolicyInput`). Validation accepts
  1–100 known ISO 639-1/BCP 47 primary codes (the union of the supported model language
  sets and the fork writing-system table), folds aliases (`iw`→`he`, `jw`→`jv`,
  `in`→`id`, `ji`→`yi`, `nb`→`no`, `fil`→`tl`, `cmn`→`zh`), rejects malformed/whitespace
  padded/oversized/unknown codes with an `expected_languages` error, and treats a non-empty
  single `language` hint as higher precedence so the list is omitted from worker clips.
- **Pinned fork**: `[patch.crates-io]` pins `transcribe-cpp`, `transcribe-cpp-sys`, and
  `transcribe-cpp-types` to `anomalyco/transcribe.cpp@e5570b1e4584eacfb075d245366dc22a940e0f6e`
  (MIT, based on 0.6.0). The fork adds `allowed_languages` plus per-result
  `language_allowed_mass`/`language_fell_back` and `Capabilities::allowed_languages_mode`
  (`PICK`/`SCRIPT`/`NONE`). `[patch.crates-io]` + `Cargo.lock` resolve the git source; the
  fork also changes Parakeet, Cohere, and Metal code, so a plain-0.6.0 comparison on local
  corpus data is still required. Recorded in `THIRD_PARTY_NOTICES.md` with the removal plan.
- **Per-family behaviour**: `sap-processing::expected_languages_support` maps Whisper,
  Qwen3-ASR, and Cohere (`cohere`, `cohere_asr`, `cohere_v2`) to `Pick`; Parakeet and
  Granite Speech 5 CTC to `Script`; all other families to `Unsupported`. The GPU engine
  trusts the loaded model's `Capabilities::allowed_languages` for the runtime mode and
  uses the architecture map only for the initial review threshold (Whisper 0.7,
  Qwen3/Cohere 0.9). Unsupported GPU models and legacy HTTP sidecars append
  `"<model> does not support expected_languages; expected_languages ignored"` to
  `Transcript.warnings`; no-list/language-hint results are unchanged.
- **Evidence and review flags**: `Transcript.language_evidence` is optional and omitted
  from JSON when absent, so no-list results are byte-compatible. For supported `Pick`
  runs it records `allowed_mass`, `fallback_used`, and `low_score`; `Script` sets evidence
  with `allowed_mass: null`. Chunked window and ROVER merges keep the minimum allowed mass
  and OR the fallback/low-score flags. A low score sets existing
  `flagged_for_review = true` on utterances; when #135's richer flag reasons land, map
  `low_score` to its uncertain-language reason. The engine does not pass
  `fallback_language` to the fork because that would still force a listed language.
- **Detector/router seam**: #133 and #134 are not on this branch. Detector/router
  integration should read `TranscribePolicy::effective_expected_languages()` for the
  effective list and `LanguageEvidence::low_score` to route unlisted speech to "something
  else". Until then the transcript carries the chosen listed language plus the evidence
  and review flag, and low-score review remains the visible signal.
- **SDK generation note**: `openapi-typescript` 7.13 declares a `typescript@^5.x` peer but
  this workspace catalogs TypeScript 7.1.2, whose JS API no longer exposes
  `factory.createKeywordTypeNode`; generation was run with a temporary TypeScript 5.9.3
  install. Also the base branch's committed `public.json` was stale and missed the
  `/metrics` operation already present in the Rust OpenAPI document; regenerating added
  `metrics` as a raw-endpoint exclusion in the server SDK contract test.
- **Tests run**: `cargo test -p sap-domain -p sap-processing -p sap-gpu-worker` and
  `cargo test -p sap-gpu-worker --features engine --lib` (compiled the pinned C++ fork on
  this host without weights), `cargo test -p sap-server openapi --lib`,
  `bun test` for both SDKs (server 48, client 89). No model weights or cloud services were
  used.
- **Manual/unverified follow-ups**: own-corpus (`tuning`-allowed `dev`) threshold tuning
  and listed/unlisted catch/false-positive measurement; real GPU/weights assertions on
  Whisper/Qwen3/Cohere/Parakeet/Granite; comparing the fork against plain 0.6.0; checking
  whether upstream accepts `allowed_languages` and deciding when to drop `[patch.crates-io]`;
  and wiring #133/#134 "something else" routing (including any future fallback-language
  selection) once those branches exist.
