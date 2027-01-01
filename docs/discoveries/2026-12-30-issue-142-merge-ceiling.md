# Discoveries — Issue #142: oracle merge-ceiling diagnostic

## What was added

- `sap-asr-eval merge-ceiling --corpus <manifest> --run <run> [--data-dir <dir>]
  [--split test|dev|all] [--json] [--strict] [filters]` computes the oracle
  best-possible merge ceiling from saved run hypotheses against the
  human-verified reference. It uses the repository's normalization v3 (so
  punctuation/number format differences are not errors), counts substitutions,
  deletions and insertions separately, aggregates by domain/language and language
  (for per-language decisions), and reports model disagreement plus how often
  each model is right/solely right when models disagree. Declared per-model
  language support excludes unsupported groups from scoring/oracles without
  counting them as missing; tuning eligibility is computed per language from its
  contributing items, and blocked items/languages are reported. Mixed-language
  items with partial coverage (a declared-supporting model lacks an alignment) are
  dropped consistently from all systems in that language slice so per-system item
  sets stay equal; the decision oracle is chosen only from oracle systems actually
  produced. Text output renders session-bootstrap system intervals and paired
  WER-difference intervals.
- The study was pre-registered in `docs/merge-ceiling-preregistration.md` at
  commit `1ff428e` before running the tool: build #143 only if the oracle merge
  has at least 20% fewer errors than the best single model, per language; only
  `dev` data whose corpus and run uses allow `tuning` may choose a decision.
  The tool uses the shared `Corpus::item_allows` / `RunRecord::item_allows`
  checks and reports `diagnostic_only` for test data and legacy runs without
  recorded allowed uses.
- Oracle definition: each hypothesis is token-aligned to the reference; at each
  reference-token disagreement the oracle takes a correct word if any model has
  it, and at each gap keeps only the shortest model insertion count. Reference
  words no model recognizes remain substitutions/deletions; an insertion remains
  only if every model inserts there. This is deliberately optimistic: it is a
  ceiling, not a reachable merge.

## Local pilot run (compatible saved run)

Only `local-10.json` matched `pilot-3` (15 `test` items, Qwen3-ASR-1.7B +
Parakeet TDT 0.6B v3 int8 + Whisper large-v3 int8 + consensus). `local-1`..`4`
are `pilot-1` and `local-5`..`9` are `pilot-2`, so they are refused for the
`pilot-v3` manifest. `local-10.json` is a legacy run file: it has no recorded
`allowed_uses`, no word chunks, no per-item latency and no GPU memory, so it can
be scored diagnostically (manifest allows evaluation) but is refused for tuning by
the shared run check. All `pilot-v3` items are also `test` split. Result:
`tuning_eligible=false`; every language decision is `diagnostic_only`.

Exact commands:

```bash
cargo build -p sap-asr-eval --bin sap-asr-eval
target/debug/sap-asr-eval merge-ceiling \
  --corpus eval/corpus/pilot-v3.json \
  --run /home/sam/repos/sap/eval-data/runs/local-10.json \
  --split test --json > /tmp/opencode/issue142-merge-ceiling-pilot3.json
target/debug/sap-asr-eval merge-ceiling \
  --corpus eval/corpus/pilot-v3.json \
  --run /home/sam/repos/sap/eval-data/runs/local-10.json \
  --split test > /tmp/opencode/issue142-merge-ceiling-pilot3.txt
```

### Per-language results (pilot-3, test, diagnostic only)

Cell format: `errors / reference tokens` with `(sub/del/ins)`; WER in parentheses.
Brackets are session-bootstrap WER intervals; oracle improvements are relative
error reduction vs the best single model and the paired session WER difference
interval in percentage points.

| Language | qwen3 | parakeet | whisper | consensus (ROVER) | best single | oracle qwen+parakeet | oracle qwen+whisper | oracle parakeet+whisper | oracle all 3 |
|---|---|---|---|---|---|---|---|---|---|
| en (7 sessions) | 27/197 (11/16/0), 13.71% [0.00, 41.01] | 15/197 (14/0/1), 7.61% [0.29, 19.02] | 76/197 (9/66/1), 38.58% [12.35, 57.01] | 27/197 (11/15/1), 13.71% [1.68, 39.68] | parakeet 7.61% | 9/197 (9/0/0), 4.57%, +40.00% | 24/197 (8/16/0), 12.18%, -60.00% | 10/197 (9/0/1), 5.08%, +33.33% | 8/197 (8/0/0), 4.06% [0.00, 9.94], +46.67% fewer errors, -3.55 pp [-8.70, -0.44] |
| es (4 sessions) | 4/98 (4/0/0), 4.08% [1.56, 6.25] | 19/98 (3/16/0), 19.39% [2.00, 62.50] | 18/98 (6/12/0), 18.37% [2.00, 58.75] | 13/98 (13/0/0), 13.27% [2.00, 40.00] | qwen3 4.08% | 3/98 (3/0/0), 3.06%, +25.00% | 3/98 (3/0/0), 3.06%, +25.00% | 18/98 (6/12/0), 18.37%, -350.00% | 3/98 (3/0/0), 3.06% [1.25, 4.88], +25.00% fewer errors, -1.02 pp [-2.68, 0.00] |
| fr (4 sessions) | 5/140 (4/1/0), 3.57% [0.73, 6.25] | 48/140 (8/40/0), 34.29% [3.28, 78.71] | 42/140 (15/27/0), 30.00% [2.19, 70.32] | 3/140 (3/0/0), 2.14% [0.00, 5.59] | qwen3 3.57% | 3/140 (3/0/0), 2.14%, +40.00% | 3/140 (3/0/0), 2.14%, +40.00% | 39/140 (12/27/0), 27.86%, -680.00% | 3/140 (3/0/0), 2.14% [0.00, 5.59], +40.00% fewer errors, -1.43 pp [-3.28, 0.00] |

Negative oracle reductions vs best single happen only for a pair that excludes
the best single model (for example `qwen3+whisper` on en vs parakeet); each
oracle is always at least as good as its own constituent models. The all-3 oracle
meets the 20% rule on the pilot for en (+46.67%), es (+25.00%) and fr (+40.00%).

Disagreement on reference tokens (all three individual models):

- en: 78/197 = 39.59% disagree; oracle can fix 74, all models wrong on 4.
  Right at disagreements / solely right: parakeet 68/16, qwen3 55/1,
  whisper 7/1.
- es: 18/98 = 18.37% disagree; oracle can fix 17, all wrong on 1. Right/solely:
  qwen3 16/15, parakeet 1/0, whisper 2/0.
- fr: 50/140 = 35.71% disagree; oracle can fix 50, all wrong on 0. Right/solely:
  qwen3 48/36, parakeet 5/0, whisper 11/0.

Domain/language groups (all-3 oracle errors / best single errors): long/en 0/0,
meetings/en 4/7, misc/en 4/5, mixed/en 0/0, misc/es 2/3, mixed/es 1/1, misc/fr
3/5, mixed/fr 0/0. The long item is a composed repeat of pilot clips and the
mixed item is one composed turn recording, so these are not independent quality
estimates; clear read speech and short meetings dominate the pilot.

## Conclusion for #142 / #143

- **The pilot ceiling does not rule out further work**: on this optimistic oracle
  pilot, all three languages clear the pre-registered 20% error-reduction bar
  (+46.67% en, +25.00% es, +40.00% fr for all three models; qwen3+parakeet alone is
  +40.00%, +25.00%, +40.00%). That supports preparing the definitive #142 study, but
  does **not** justify implementing #143 yet.
- **The definitive decision is still open** because every pilot number is
  `diagnostic_only`: pilot-v3 is acceptance-only, all `test`, tiny (7
  sessions/197 en tokens, 4/98 es, 4/140 fr), has no real distant/noisy/long
  sessions, and `local-10.json` is a legacy run without recorded allowed uses.
  It also cannot provide per-model speed/GPU memory (no recorded latency and no
  GPU memory fields).
- **Asset-blocked for the full study**: #141 Cohere implementation/weights are
  not available locally (local model directory has no Cohere weights/service),
  and `corpus-v1` has no checked-in manifest or acquired audio locally
  (`eval/corpus/` only has `pilot-v3.json`; `/home/sam/repos/sap/eval-data/audio`
  has only the 15 pilot files; free disk space is insufficient to acquire the
  multiple-GB corpus/AISHELL archives and Cohere weights). Do not fabricate the
  full Cohere/corpus run.
- **What remains for the definitive #142/#143 decision**: make #141 Cohere
  runnable with pinned weights; acquire `corpus-v1` and run each model
  (Cohere, Qwen with/without key terms, Parakeet, Nano as configured, and
  today's ROVER) on the RTX 4090 using the governed dev/test split; record model
  versions, hardware, latency and peak GPU memory; run `merge-ceiling` on the
  tuning-eligible dev data first (setting/decision checks) and report the final
  numbers from `test` per language, including clear/distant/noisy/long/
  code-switching conditions and key-term/whole-sentence metrics from issue #142.

## Validation

- `cargo fmt -p sap-asr-eval -- --check`
- `cargo test -p sap-asr-eval --lib` — 151 passed (includes 18 new
  merge-ceiling/CLI tests covering oracle disagreement fixes, insertion
  shortest-count, normalization, mixed-language attribution, unsupported
  language groups, per-language tuning eligibility/blocked items, single-model
  diagnostic labeling, three-model pairs/all/disagreement, error breakdowns
  against `score_item`, rendered intervals/deltas, partial mixed-language
  coverage consistency, shared allowed-use/tuning labels, threshold decisions,
  paired-interval sign, and missing-model handling).
- `cargo clippy -p sap-asr-eval --all-targets -- -D warnings` — passed (only
  unrelated Cargo manifest lint-inheritance warnings from existing crates).
- `cargo test -p sap-asr-eval --test e2e_api` could not link locally because the
  shared disk filled (`No space left on device` / linker bus error); the
  integration test was not changed by this work.
