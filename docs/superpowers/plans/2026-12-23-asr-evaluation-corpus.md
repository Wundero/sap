# ASR Evaluation Corpus implementation plan

**Goal:** Add a corpus manifest, word-error scorer, paired comparison reports, and a runner
that captures every ASR model's output from the production consensus pipeline.

**Architecture:** A new `sap-asr-eval` library and CLI validates and fetches corpus items,
runs production transcribers with recording wrappers, and reports per-language/domain scores
with session bootstrap intervals. Media and run files stay outside git.

**Tech Stack:** Rust 2024, serde, tokio, reqwest, sha2, unicode-normalization, existing
`sap-processing` and `sap-domain` types.

**Spec:** `docs/superpowers/specs/2026-12-23-asr-evaluation-corpus-design.md`

## Global Constraints

- Scores cover words only; do not add timestamp or speaker scoring.
- Report by language and domain; never average WER across languages.
- Only `human_verified` references contribute quality scores.
- Restricted audio and item-level hypotheses are not committed or included in shared reports.
- Do not duplicate chunking or ROVER in the evaluator; use `sap_processing` types.
- Follow workspace lints: no unsafe code, public items documented, clippy pedantic clean.

## Review Focus

- Empty references and hypotheses: an empty hypothesis deletes words; an empty reference
  does not produce a numeric WER.
- Insertions before, between, and after language segments: each is charged to a language.
- One model fails while consensus succeeds: per-model evidence is excluded, consensus is kept.
- A recording contributes many words: bootstrap resamples sessions, not words.
- A new language or domain value: accepted without evaluator changes.

## Tasks

### Task 1: Manifest and fetch

**Files:** create `crates/sap-asr-eval/Cargo.toml`, `src/manifest.rs`, `src/fetch.rs`.

**Interfaces:** `Corpus::load(path) -> Result<Corpus>`; `Corpus::validate() -> Result<()>`;
`fetch(&Corpus, data_dir) -> Result<FetchSummary>`.

- [ ] Test duplicate IDs, unsafe relative paths, missing public license terms, and
  model-generated references loads successfully.
- [ ] Implement deserialization, validation, checksum verification, and download-to-temp
  followed by rename.
- [ ] Commit.

### Task 2: Normalization and scoring

**Files:** create `src/normalize.rs`, `src/score.rs`.

**Interfaces:** `normalize(text, language) -> Vec<String>`;
`score_item(reference, hypothesis) -> Result<ItemScore>`.

- [ ] Test English diacritic folding, retained French/Spanish diacritics, punctuation,
  substitutions, deletions, insertions, empty hypotheses, and mixed-language attribution.
- [ ] Implement token normalization, rolling-row WER for single-language items, and token
  alignment for mixed items.
- [ ] Commit.

### Task 3: Report and paired comparisons

**Files:** create `src/report.rs`, `src/stats.rs`.

**Interfaces:** `report(corpus, run, baseline, tolerance) -> Report`;
`Report::render_text() -> String`.

- [ ] Test deterministic session bootstrap, paired improvement/regression/uncertain
  classification, exclusion of model-generated references, and per-language/domain grouping.
- [ ] Implement aggregation, bootstrap, comparison, and text/JSON rendering.
- [ ] Commit.

### Task 4: Production runner

**Files:** create `src/runner.rs`, `src/capture.rs`.

**Interfaces:** `run_corpus(corpus, data_dir, config) -> Result<RunRecord>`;
`run_with_transcribers(...)` for tests.

- [ ] Test a successful model, a failing model with successful consensus, consensus failure,
  and captured per-model text with real chunking.
- [ ] Implement recording wrappers and production HTTP client configuration; save model
  versions/settings and per-item results.
- [ ] Commit.

### Task 5: CLI and corpus documentation

**Files:** create `src/lib.rs`, `src/main.rs`, `eval/README.md`, `eval/models.example.json`.

- [ ] Test command parsing and end-to-end validate/report against a fixture.
- [ ] Implement `validate`, `fetch`, `run`, and `report` commands.
- [ ] Document adding corpora, languages, models, and the private-data rules.
- [ ] Run formatting, tests, and clippy; commit.
