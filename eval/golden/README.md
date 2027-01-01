# Golden evaluation set

`golden-v1.json` is the governed evaluation set for the model promotion gate.
It contains only permissively licensed or clearly synthetic/acted audio, with a
source record and attribution on every item:

| Source | Terms | Items | Attribution |
|---|---|---|---|
| Google FLEURS (en/fr/es test read speech) | CC BY 4.0 | 6 | Google FLEURS speech corpus, CC BY 4.0 |
| AMI Meeting Corpus (short manual-annotation rows) | CC BY 4.0 | 2 | AMI Meeting Corpus, CC BY 4.0 |
| PriMock57 mock primary-care consultations | CC BY 4.0 | 1 | PriMock57 mock primary-care consultations (Korfiatis et al., 2022), CC BY 4.0 |

PriMock57 is performed by actors as mock consultations (`recording_source: acted_mock`);
no real patient recordings are used. Clinical entity recall is annotated from the
reference transcript (`headache` and dosage/phrase vocabulary). Audio and externalized
share-alike reference files are never committed: acquire them into an external data
directory with:

```bash
python3 eval/tools/acquire_pilot.py \
  --spec eval/acquisition/golden-v1.json --data-dir /srv/sap-eval
```

The acquisition spec is the builder for the manifest; `golden-v1.json` is checked in
with pinned source revisions, checksums, sources, licenses and attribution. `sap eval`
rejects a golden manifest containing a non-permissive/non-synthetic license, missing
attribution or source, clinical audio that is not synthetic/acted, or an item that does
not allow evaluation use. Saved runs record the SHA-256 of the exact manifest bytes as
`corpus_commit`, so the gate refuses to compare runs evaluated against different golden
set commits.

`thresholds.json` holds the per-slot gate policy (WER, clinical entity recall,
diarization error rate, latency p95, and optional key-term added-term slots
`keyterm_added_terms` / `keyterm_added_clip_share`). These are initial policy limits, not measured
model results; change them through review rather than tuning on the golden test split.
