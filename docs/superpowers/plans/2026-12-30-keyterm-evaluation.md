# Key-Term Evaluation Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Measure key-term recall, wrong additions, other word errors, and long-list speed for `sap-asr-eval` by model and language across none/own/long conditions, with a gate slot that fails excessive additions and a synthetic EN/FR/ES corpus spec.

**Architecture:** Add typed optional key-term metadata to corpus items and a `keyterms` evaluation module in `sap-asr-eval`. The runner executes no-terms, own-terms, and long-list conditions for items that declare key-term metadata, stores own/long results in `RunRecord.keyterm_results`, and reports per system/language metrics. E2E sends the same three policies through the API. The gate reads the long-list added-term metric. Acquisition gains a synthetic key-term adapter/spec for placeholder metadata/audio.

**Tech Stack:** Rust 2024 (`sap-asr-eval`, `sap-domain`, `sap-processing`, serde, tokio), Python 3 unittest acquisition tooling.

**Spec:** GitHub issue #179 (`gh issue view 179 --repo Wundero/sap`).

## Global Constraints

- Shared allowed-use checks (`Corpus::item_allows` / `RunRecord::item_allows` and helpers) apply everywhere; no override flag.
- Keyterm limits come from `sap_domain::MAX_KEYTERMS` (128) and keyterm validation rules.
- No real patient names; no bulk downloads or cloud calls.
- Audio/reference media stays outside git (except metadata/spec manifests).
- Alternate spellings count as correct only when the evaluation policy enables them.
- Format/tests/clippy (`-D warnings`) for touched packages; new discovery file; atomic conventional commits; open PR against `main` with `Refs #179`.

## Review Focus

- Distractor with no spoken term but hinted target term: hypothesis containing the hinted term must count as added wrongly, not found.
- Term with an alternate spelling: output with the alternate must be missed when policy disallows alternates and found when policy allows them.
- Long-list condition with 128 entries: own terms are included, duplicates removed, and limit never exceeded.
- Report/gate with an item whose allowed uses exclude evaluation: item is excluded from run/report/gate key-term metrics.
- Gate threshold configured on a run with no long-list keyterm results: slot fails as unmeasured instead of passing silently.

---

### Task 1: Corpus key-term schema and evaluation module

**Files:**
- Create: `crates/sap-asr-eval/src/keyterms.rs`
- Modify: `crates/sap-asr-eval/src/manifest.rs`, `crates/sap-asr-eval/src/lib.rs`

**Interfaces:**
- Produces: `manifest::{KeytermKind, KeytermTerm, KeytermMetadata}`, `Item.keyterms: Option<KeytermMetadata>`, `keyterms::{KeytermEvaluationPolicy, KeytermCondition, KeytermMetrics, KeytermLanguageReport, KeytermSpeed, keyterm_entries, keyterm_reports, keyterm_added_summary}`.

- [ ] **Step 1: Add failing tests for metadata validation, condition entries, alternate policy, added terms/clip share, other word errors, and speed.** Put metric/condition tests in `keyterms.rs`; metadata validation tests in `manifest.rs`.
- [ ] **Step 2: Run `cargo test -p sap-asr-eval keyterms` and confirm failure to compile/missing items.**
- [ ] **Step 3: Implement types, validation, conditions, and metric computation using normalized token matching; update all `Item` struct literals with `keyterms: None`.**
- [ ] **Step 4: Re-run the focused tests; expect pass.**

### Task 2: Runner executes all three conditions

**Files:**
- Modify: `crates/sap-asr-eval/src/runner.rs`, `crates/sap-asr-eval/src/cli.rs`

**Interfaces:**
- Consumes: `keyterms::{KeytermEvaluationPolicy, KeytermCondition, keyterm_entries}`.
- Produces: `RunnerConfig.keyterms`, `RunRecord.keyterm_policy`, `RunRecord.keyterm_results: BTreeMap<String, BTreeMap<String, BTreeMap<KeytermCondition, SystemResult>>>`, `RunRecord::keyterm_result`, CLI `--accept-alternate-spellings` and `--keyterm-long-list-size`.

- [ ] **Step 1: Write failing runner test with a policy-recording transcriber on term + distractor corpus; assert 3 calls/item, own/long policies, results stored, and resume skips completed conditions.**
- [ ] **Step 2: Run focused runner test and confirm failure.**
- [ ] **Step 3: Add config/record fields, validate policy, run conditions for items with metadata, persist/filter keyterm results on resume and `filter_allowed`, add CLI flags.**
- [ ] **Step 4: Re-run focused tests; expect pass.**

### Task 3: Report key-term measures and allowed-use filtering

**Files:**
- Modify: `crates/sap-asr-eval/src/report.rs`, `eval/tools/aggregate_baseline.py`, `eval/tools/test_aggregate_baseline.py`

**Interfaces:**
- Consumes: `keyterms::keyterm_reports`, `RunRecord::keyterm_result`.
- Produces: `Report.keyterms: Vec<KeytermLanguageReport>`, text render lines, JSON output; `RunRecord.keyterm_results` filtered with systems.

- [ ] **Step 1: Write failing report tests: per model/language metrics from none/own/long, alternate-policy effect, allowed-use exclusion removes keyterm item, text/JSON rendering.**
- [ ] **Step 2: Run focused report tests and confirm failure.**
- [ ] **Step 3: Implement report collection from filtered corpus/run, render text, preserve keyterms in aggregate baseline script.**
- [ ] **Step 4: Re-run focused tests and baseline Python tests; expect pass.**

### Task 4: End-to-end key-term scenarios

**Files:**
- Modify: `crates/sap-asr-eval/src/e2e.rs`, `crates/sap-asr-eval/tests/e2e_api.rs`

**Interfaces:**
- Consumes: `keyterm_entries`, `KeytermCondition`; `policy_for` extended to serialize `keyterms` into request policy.

- [ ] **Step 1: Write failing E2E test on a keyterm corpus with upload-only config: expect three uploads per item, `keyterm_results` for own/long, report keyterm metrics present, resume skips all three.**
- [ ] **Step 2: Run focused E2E test and confirm failure.**
- [ ] **Step 3: Implement condition loop, save/finish/resume handling, policy serialization, quality-margin bypass for non-none conditions.**
- [ ] **Step 4: Re-run E2E tests; expect pass.**

### Task 5: Evaluation gate slot for added terms

**Files:**
- Modify: `crates/sap-asr-eval/src/gate.rs`, `docs/model-evaluation.md`, `eval/golden/README.md`

**Interfaces:**
- Consumes: `keyterms::keyterm_added_summary`.
- Produces: `GateThresholds.keyterm_added_terms`, `GateThresholds.keyterm_added_clip_share`, gate metric slots failing excessive additions and unmeasured values.

- [ ] **Step 1: Write failing gate tests: candidate with too many added terms fails `max`; current/candidate within limit pass; unmeasured candidate fails configured slot; allowed-use filtering still applies.**
- [ ] **Step 2: Run focused gate tests and confirm failure.**
- [ ] **Step 3: Implement threshold fields/validation, compute long-list added count and affected clip share from filtered corpus, add slots and docs.**
- [ ] **Step 4: Re-run gate tests; expect pass.**

### Task 6: Syntactic key-term corpus spec, manifest, acquisition, Qwen hook, docs

**Files:**
- Modify: `eval/tools/acquire_pilot.py`, `eval/tools/test_acquire_pilot.py`, `eval/README.md`, `eval/baselines/README.md`
- Create: `eval/acquisition/keyterms-v1.json`, `eval/corpus/keyterms-v1.json`, `eval/models.keyterms-qwen.json`, `docs/discoveries/2026-12-30-issue-179-keyterm-evaluation.md`

- [ ] **Step 1: Write failing Python tests for `synthetic_keyterms` adapter: deterministic placeholder WAV checksums, keyterms metadata copied, validation rejects distractor term spoken in reference / invalid term metadata, spec covers en/fr/es term + distractor.**
- [ ] **Step 2: Run Python tests and confirm failure.**
- [ ] **Step 3: Implement adapter, validation, `write_item` keyterms passthrough; add acquisition spec with EN/FR/ES term/distractor clean/noisy/silence clips and no real patient names; build manifest with external data dir and copy it into `eval/corpus/keyterms-v1.json`; add Qwen baseline model config and docs covering format, manual clip generation/review, conditions, metrics, alternate policy, gate, allowed uses.**
- [ ] **Step 4: Run Python tests and corpus validation; expect pass.**

### Task 7: Full verification, formatting, commits, PR

- [ ] **Step 1: `cargo fmt --check`/fmt touched packages; `cargo test -p sap-asr-eval`; `cargo clippy -p sap-asr-eval --all-targets -- -D warnings`; Python `unittest` for changed eval tools.**
- [ ] **Step 2: Validate checked-in keyterms manifest via CLI; run discovery writeup.**
- [ ] **Step 3: Commit atomically, push `issue/179-key-term-eval`, open PR against `main` with body `Refs #179`; report URL.**
