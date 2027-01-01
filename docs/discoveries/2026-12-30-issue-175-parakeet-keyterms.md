# Discoveries — issue #175: Parakeet key terms

- **Fork vocabulary surface**: the pinned `anomalyco/transcribe.cpp@e5570b1` fork
  (already pinned by #174) implements Parakeet vocabulary biasing for transducer
  heads (`Feature::Vocabulary`, false for CTC). `RunOptions::vocabulary` is the
  audio-checked term list; the optional `RunExtension::ParakeetVocabulary` (`PKVB`
  extension, accepted only by Parakeet transducers) adds `boost`, `sounds_like` pairs
  `(vocabulary index, spelling)`, and `contextual_terms`. TDT rescores word spans
  against the term over the same encoder frames and replaces only when the term's
  alignment score plus per-piece boost wins; RNN-T runs a vocabulary-tree shadow
  decode. Exact `sounds_like` spellings are replaced without acoustic scoring, so the
  worker sends them only when `find_replace` has `replace: true` and the spelling maps
  to an existing keyterm. `replace: false` warn-only rules and keyterm group
  alternates stay ordinary audio-checked vocabulary instead.
- **Limits and warnings**: Parakeet caps vocabulary at 128 terms, 128 UTF-8 bytes per
  term/spelling, and 256 sounds-like spellings; the worker truncates in priority order
  (canonical spellings first) and appends count-only warnings (`... dropped N of M
  terms`, `... dropped N spelling(s)`). The fork also silently skips terms longer than
  12 SentencePiece pieces or with unwritable characters. API validation still caps
  policy entries separately (128 entries, 128 characters, 2048 total).
- **Log privacy**: the fork's native warnings include skipped term text and DEBUG
  lines include replacement terms. The GPU child previously let native logs fall back
  to inherited stderr, so `TranscribeCppEngine::new` now calls
  `transcribe_cpp::disable_logging()`; worker warnings/errors contain only model ids
  and counts, never term/prompt/hint text. Existing policy validation and HTTP
  sidecar errors already avoid echoing patient data.
- **Live draft hints**: `clip_policy_for` previously flattened `TranscribePolicy.hints`
  into `ClipPolicy.keyterms`, and the engine merged hints into vocabulary. Hints now
  travel separately in `ClipPolicy.hints`; `plan_biasing` excludes them from Parakeet
  vocabulary (`KeytermLimits::hints_as_vocabulary = false`), while non-Parakeet GPU
  models keep their prior hint-as-vocabulary behavior. Parakeet has no prompt slot, so
  prompts are dropped with a transcript warning.
- **Capability routing**: the engine stores runtime facts at load (`Feature::Vocabulary`,
  `Feature::ContextPrompt`, PKVB extension acceptance) instead of relying only on
  manifest labels. Models without vocabulary capability get no vocabulary and a
  `{model} does not support keyterm biasing; keyterms ignored` warning; prompts without
  context-prompt support warn similarly. Shared warning helpers now also cover native
  Candle Whisper and stateful live streaming; windowed live sessions use the configured
  model path and apply keyterms/prompts according to its capabilities.
- **No-keyterm parity**: an empty policy produces an empty `BiasingPlan` (no
  vocabulary, no extension, no warnings, no transcript changes); existing expected
  languages/flags/truncation behavior is unchanged.
- **Manual validation with #179**: not in this branch and not run here. On dedicated
  `dev` data that allows `tuning`, compare Parakeet with no terms, plain 0.6.0 term
  boosting, and the pinned fork (including sounds-like), measuring terms found, terms
  added wrongly, other word errors, and speed; then choose boost (currently fork
  default 1.5) and update the docs/default if the data says so. Requires local model
  weights/GPU; no cloud or bulk data used.
- **Verification**: `cargo fmt -p sap-processing -p sap-gpu-worker -p sap-candle
  -p sap-server -- --check` clean; `cargo test -p sap-processing -p sap-gpu-worker
  -p sap-candle --lib` green (269 + 39 + 16 tests), `cargo test -p sap-gpu-worker
  --features engine --lib` green (39 tests, native fork linked), and
  `cargo test -p sap-server --lib session::tests` green (4 tests). Full
  `cargo test -p sap-server --lib` has 18 pre-existing failures from local Postgres
  schema mismatch (`Migration(VersionMismatch(28))`), unrelated to this change.
  Clippy with `-D warnings -A clippy::cargo` (cargo lints are pre-existing workspace
  metadata/multiple-version findings) is clean for `sap-processing`, `sap-gpu-worker`
  (default and `--all-features`), `sap-candle`, and `sap-server`. Real-weight
  Parakeet/vocabulary behavior, plain-vs-fork comparison, corpus WER and boost tuning
  remain unverified until #179.
