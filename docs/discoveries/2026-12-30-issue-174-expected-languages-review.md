# Discoveries — issue #174 review fixes

- **Live sessions and shadow policy**: non-streaming live `publish_track` used to
  synthesize `policy.language` from the track/detected language on every window; after
  the first window that made `effective_expected_languages()` return `None` and dropped
  the list. `policy_with_detected_language` now only fills `language` when the policy has
  no expected-language list, and both the live window and shadow evaluation use it. Live
  windows merge `window.language_evidence` conservatively and reapply review flags across
  all accumulated utterances. A two-window WebSocket test creates a session with raw
  aliases `["iw", "EN-us", "es_MX", "he"]`, checks both transcriber calls receive
  `expected_languages: ["he", "en", "es"]` and `language: null`, and checks the second
  low-score window flags both stored utterances and keeps the minimum mass.
- **Live streaming**: `Transcriber::open_stream` carries only one language hint, not a
  list. Live streaming paths now append
  `live streaming does not support expected_languages; expected_languages ignored` to the
  provisional transcript (tested over the WebSocket path) instead of silently ignoring it.
- **Native Candle Whisper**: the native path previously dropped `expected_languages`.
  `resolve_language` now restricts its tokenizer language-token choice to the list,
  computes `allowed_mass` from the logits softmax over all candidates, and emits
  `LanguageEvidence` with the Whisper review threshold (`0.7`) so low scores flag review.
  `WhisperOutput` carries evidence and warnings through `into_transcript`; English-only
  checkpoints return `allowed_mass: 1.0` when `en` is listed and otherwise append an
  English-only ignored warning instead of silently ignoring. Pure logit-selection and
  evidence/provenance tests run without weights.
- **Normalization boundary**: validation now both accepts aliases/subtags and normalizes
  them to canonical lowercase primary subtags with first-seen deduplication (`iw`→`he`,
  `EN-us`→`en`, `es_MX`→`es`, `fil`→`tl`, `nb`→`no`, `jw`→`jv`, `in`→`id`, `ji`→`yi`,
  plus SAP's `cmn`→`zh`). `normalize_policy_json` updates API policy JSON in place at all
  job/session/recording/retry/conversation acceptance points; workers and live sessions
  normalize defensively on load; GPU clip/engine and Candle mapping canonicalize again
  before forwarding. The pinned fork's `src/transcribe-allowed-languages.cpp` canonical
  function was inspected at commit `e5570b1e` and matches lowercase primary subtags with
  the same fork aliases, so the forwarded canonical list is accepted; whitespace-padded
  input is rejected up front.
- **Support-map aliases**: `granite`, `granite_speech`, and `granite_speech_nar` now map
  to `Script` alongside `granite_speech5_ctc` / `granite_speech_5_ctc`.
- **Docs corrections**: discovery/OpenAPI/docs now name `Capabilities::allowed_languages`
  (C field `allowed_languages_mode`), describe the SAP-vs-fork alias sets accurately, and
  state the evidence guarantees (Pick with a matched model code reports mass; Script has
  `allowed_mass: null`; unsupported/streaming/English-only ignore-warnings omit evidence).
- **Verification**: `cargo test -p sap-domain -p sap-processing -p sap-gpu-worker
  -p sap-candle`; `cargo test -p sap-gpu-worker --features engine --lib`;
  `cargo test -p sap-server --lib openapi`; fresh local Postgres
  `sap_test_174` for `live_provisional` (3 tests) and `live_streaming` (7 tests);
  `cargo clippy -p sap-domain -p sap-processing -p sap-gpu-worker -p sap-candle
  -p sap-server --all-targets -- -D warnings -A clippy::cargo`;
  `cargo clippy -p sap-gpu-worker --all-targets --all-features -- -D warnings
  -A clippy::cargo`; both SDK `bun test` suites. No weights or cloud calls. Real GPU/model
  inference and corpus threshold tuning remain manual.
