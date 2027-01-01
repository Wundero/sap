# Merge-ceiling study pre-registration (#142)

Written before running the oracle merge-ceiling tool on any saved run.

## Decision rule

Build a merge implementation (#143) for a language only if the best-possible
(oracle) merge of the candidate models has **at least 20% fewer errors** than the
best single model on that language.

Relative error reduction is fixed as:

```
(best_single_errors - oracle_errors) / best_single_errors
```

Zero best-single errors count as no reduction (an oracle cannot reduce zero
errors), so the criterion is not met.

The threshold is **20% (0.20)** and will not be changed after seeing results.

## Eligibility

- Only `dev` split items whose corpus and saved-run recorded uses both allow
  `tuning` may choose a per-language decision. The shared `Corpus::item_allows` /
  `RunRecord::item_allows` checks are used; older runs with no recorded uses are
  refused for tuning.
- Reports on `test` split data, or runs without tuning-allowed dev items, are
  labelled `diagnostic_only`. They can show whether further work is plausible but
  cannot make the definitive #142/#143 decision.
- The final decision needs per-language measurements from the governed corpus on
  both dev (settings/eligibility) and test (reported result), with Cohere (#141)
  and the full corpus-v1 available.

## Oracle definition

Each saved model hypothesis is token-aligned to the human-verified reference with
the repository's normalization (punctuation and number formatting differences are
not errors). The oracle merge picks the correct token at each disagreement when
any model has it. Reference tokens no model recognizes remain errors; a gap
insertion remains an error only when every model inserts there (the shortest
model's insertion count is used). Errors are split into substitutions, deletions,
and insertions. Disagreement counts report how often models differ on a reference
token and which model is correct when they differ.

## Scope and limits for the local pilot run

- Existing local saved pilot runs live outside git under
  `/home/sam/repos/sap/eval-data/runs`; the pilot-3 run (`local-10.json`) is a
  legacy-format run without recorded `allowed_uses`, word chunks, per-item
  latency, or GPU memory. It is therefore diagnostic-only and cannot choose the
  #142 decision.
- `eval/corpus/pilot-v3.json` is acceptance-only (all `test`) and too small for
  the definitive decision.
- Cohere (#141) implementation/weights and `corpus-v1` are not available on the
  local disk, so the full Cohere/corpus run is asset-blocked and will not be
  fabricated.
