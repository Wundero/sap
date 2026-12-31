# Merge-ceiling study tool Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [x]`) syntax for tracking.

**Goal:** Add an automatic oracle merge-ceiling report over saved run hypotheses and run it on the compatible local pilot-3 run and manifest.

**Architecture:** Add a pure module `crates/sap-asr-eval/src/merge_ceiling.rs` that reuses `Corpus`, `RunRecord`, shared allowed-use filtering/tuning checks, normalization, and bootstrap statistics. It aligns each model transcript to the human-verified reference, constructs the best-possible merged counts/text, aggregates by domain/language and language, and emits JSON/text through a new `merge-ceiling` CLI subcommand. Add pre-registration, tests, and a discovery note with measured pilot numbers and asset blockers.

**Tech Stack:** Rust 2024, `sap-asr-eval`, `serde`/`serde_json`, existing normalization/scoring and allowed-use APIs.

**Spec:** Issue #142 and `docs/merge-ceiling-preregistration.md`.

## Global Constraints

- Minimum decision gain is pre-registered at 20% fewer errors than the best single model.
- Only `dev` split data whose corpus and run uses allow `tuning` may choose a decision; test/legacy runs are `diagnostic_only`.
- Use the shared allowed-use checks (`Corpus::item_allows` / `RunRecord::item_allows` and filtering helpers); never add an override flag.
- Punctuation/number normalization follows the existing `normalize`/`normalize_mixed` profiles (v3).
- Diagnostic only: do not implement #143 or fabricate Cohere/corpus-v1 results.
- Format/test/clippy touched package; record discovery in a new file under `docs/discoveries/`.

## Review Focus

- Failed/missing model result on an item: report missing consistently instead of silently changing denominators per system.
- Mixed-language item: oracle errors and disagreement counts must be attributed to reference language, not double-counted.
- Old run file with no `allowed_uses`: still readable for diagnostic evaluation via the manifest, but never tuning-eligible.
- Tie-breaking in alignment: substitution/deletion/insertion totals must match existing `score_item` counts.
- Zero-reference or zero-error cases: no panic/division by zero in reduction or WER.

---

### Task 1: Pre-registration and plan

**Files:**
- Create: `docs/merge-ceiling-preregistration.md`
- Create: `docs/superpowers/plans/2026-12-30-issue-142-merge-ceiling.md`

- [x] Write the pre-registered 20% rule, eligibility, oracle definition, and local asset limits.
- [x] Write this plan.
- [x] Commit before computing any ceiling result.

### Task 2: Oracle alignment and aggregation

**Files:**
- Create: `crates/sap-asr-eval/src/merge_ceiling.rs`
- Modify: `crates/sap-asr-eval/src/lib.rs`
- Test: unit tests in `crates/sap-asr-eval/src/merge_ceiling.rs`

**Interfaces:**
- Consumes: `Corpus`, `RunRecord`, `AllowedUse`, `Split`, `Reference`, `SystemResult`, `normalize`, `normalize_mixed`, `bootstrap_wer`.
- Produces:
  - `pub struct MergeCeilingReport` (corpus/split/normalization/threshold/tuning_eligible/excluded uses/groups/languages)
  - `pub fn merge_ceiling_split_strict(corpus: &Corpus, run: &RunRecord, split: Option<Split>, strict: bool) -> Result<MergeCeilingReport, ReportError>`
  - `MergeCeilingReport::render_text(&self) -> String`

- [x] **Step 1: Write failing tests** for: oracle correcting a disagreement and splitting errors (`hello world`; models `hello word` and `yellow world` => oracle 0 errors, reduction 1.0, 2 disagreement tokens, each model right on one); all models inserting => insertion remains while one model omitting it removes the insertion; punctuation/numbers normalized; test split/legacy run labelled `diagnostic_only`; dev+tuning items produce threshold decision.
- [x] **Step 2: Run `cargo test -p sap-asr-eval merge_ceiling`** and verify missing module/API failure.
- [x] **Step 3: Implement alignment, oracle merge, counts/disagreement aggregation, allowed-use filtering and tuning eligibility.**
- [x] **Step 4: Run tests and verify pass.**

### Task 3: CLI `merge-ceiling`

**Files:**
- Modify: `crates/sap-asr-eval/src/cli.rs`
- Test: CLI parsing/command test in `crates/sap-asr-eval/src/cli.rs`

**Interfaces:**
- Consumes: `merge_ceiling_split_strict`, existing `Corpus::load`, `read_json`, `parse_filter`, `parse_split`, `FILTER_VALUE_OPTIONS`.
- Produces: `sap-asr-eval merge-ceiling --corpus <manifest> --run <run> [--data-dir <dir>] [--split test|dev|all] [--json] [--strict] [filters]`.

- [x] **Step 1: Write failing CLI test** that writes a temporary corpus/run and asserts `merge-ceiling --json` reports the oracle system and diagnostic label.
- [x] **Step 2: Run test to verify failure.**
- [x] **Step 3: Implement command, usage text, JSON/text output.**
- [x] **Step 4: Run test to verify pass.**

### Task 4: Run local pilot study and record discovery

**Files:**
- Create: `docs/discoveries/2026-12-30-issue-142-merge-ceiling.md`
- Modify: `eval/README.md` (document command and diagnostic/asset-blocked limits)

- [x] **Step 1: Format, test, clippy touched package.**
- [x] **Step 2: Run `merge-ceiling` on `/home/sam/repos/sap/eval-data/runs/local-10.json` + `eval/corpus/pilot-v3.json` (test diagnostic) and record exact command/numbers.**
- [x] **Step 3: Confirm Cohere/corpus-v1 full run is asset-blocked; do not fabricate.**
- [x] **Step 4: Record pilot ceiling, whether it justifies further work, remaining definitive-decision items, and commit/push/open PR with `Refs #142`.**
