# Model evaluation gate, golden set, and shadow mode

New model versions are promoted only after passing a gate on a governed golden set and
can be rolled back without losing audit history.

## Golden set

The golden set lives in [`eval/golden/golden-v1.json`](../eval/golden/golden-v1.json)
with its acquisition specification in
[`eval/acquisition/golden-v1.json`](../eval/acquisition/golden-v1.json) and policy
limits in [`eval/golden/thresholds.json`](../eval/golden/thresholds.json). It contains
only permissively licensed or synthetic/acted audio:

- Google FLEURS read speech (CC BY 4.0),
- AMI Meeting Corpus short manual-annotation rows (CC BY 4.0),
- PriMock57 mock clinical consultations, tagged `recording_source: acted_mock` (CC BY
  4.0; no real patient recordings).

Every item records its source, license, attribution, and pinned revision. The
manifest validator enforces this policy: a golden set rejects non-permissive or
unverified licenses, missing attribution or source records, items that do not allow
evaluation use, and clinical audio that is not synthetic or acted. Audio and
externalized reference files are acquired outside git with:

```bash
python3 eval/tools/acquire_pilot.py \
  --spec eval/acquisition/golden-v1.json --data-dir /srv/sap-eval
```

`golden-v1.json` is immutable once used for a gate comparison. Change the version to
publish a new golden set.

## Comparing candidate and current models

Evaluation runs record the SHA-256 of the exact corpus manifest bytes as
`corpus_commit`. Evaluate both models on the same golden manifest and commit:

```bash
target/debug/sap-asr-eval run \
  --corpus eval/golden/golden-v1.json --data-dir /srv/sap-eval \
  --models eval/models.docker.json --model current --output /srv/sap-eval/runs/current.json
target/debug/sap-asr-eval run \
  --corpus eval/golden/golden-v1.json --data-dir /srv/sap-eval \
  --models eval/models.docker.json --model candidate --output /srv/sap-eval/runs/candidate.json

sap eval \
  --golden eval/golden/golden-v1.json \
  --candidate /srv/sap-eval/runs/candidate.json \
  --current /srv/sap-eval/runs/current.json \
  --thresholds eval/golden/thresholds.json \
  --data-dir /srv/sap-eval
```

`sap eval` refuses runs recorded against a different corpus version or manifest
commit, applies the shared evaluation allowed-use check (strict for golden sets), and
requires no missing or failed golden items. Per-slot thresholds cover:

- `wer`: overall word error rate (`min`, `max`, `max_regression`);
- `clinical_entity_recall`: recall of clinical entities on clinical/acted items;
- `diarization_error_rate`: overall diarization error rate from diarization runs;
- `latency_ms`: p95 latency in milliseconds;
- `keyterm_added_terms`: wrongly added key-term count under the long-list condition;
- `keyterm_added_clip_share`: share of clips with wrongly added terms under the long-list
  condition.

Key-term slots are optional policy configuration; when configured, a missing measurement
(for example a golden set without key-term items or a run without long-list results)
fails the slot. The gate still applies the shared evaluation allowed-use check before
scoring. The command prints a pass/fail report (or `--json`) and exits non-zero when any slot
fails. Default thresholds are reviewed policy limits, not measurements; do not tune
them on the test split.

## Shadow models

`[pipeline].shadow` entries run the same validated, compliance-filtered ASR backend as
primary slots on a configurable share of sessions:

```toml
[pipeline]
asr = [{ model = "qwen3-asr", weight = 1.0 }] # manifest backend = "transcribe_cpp"
shadow = [
  { model = "parakeet-tdt-v3", url = "http://onnx-parakeet:8084", share = 0.25 },
]
```

`share` is in `0.0..=1.0` and defaults to `1.0`. Selection is deterministic per
session and model, so retries and reconnects stay in the same arm. Shadow
transcriptions run as detached background tasks after the primary transcript is
committed or published, and their errors or results never alter primary output.
Shadow runs use the same compliance requirements as the session; a shadow model that
is not permitted is filtered out rather than contacted.

## Promotion, rollback, and retired weights

Record a passing gate result against the candidate manifest before promotion:

```bash
sap eval --golden eval/golden/golden-v1.json \
  --candidate /srv/sap-eval/runs/candidate.json \
  --current /srv/sap-eval/runs/current.json \
  --thresholds eval/golden/thresholds.json \
  --record --manifest /path/to/candidate.toml --database-url "$DATABASE_URL"
```

`--record` only writes gate evidence when the gate passed and stores the manifest's
model id, version, weight checksum, golden commit, and sanitized report summary.
Runtime settings and admin panels cannot select a newly bound model without a
passing recorded gate.

Publish candidate manifests as immutable `id` + `version` files, then promote the
active manifest for a model:

```bash
sap models promote --manifest /path/to/candidate.toml --manifest-dir /models
sap models list --model qwen3-asr
sap models rollback --model qwen3-asr --manifest-dir /models
```

Promotion refuses a manifest with no passing recorded evaluation gate and then
validates and records the manifest in `model_versions` (Postgres) and atomically
rewrites the model's active manifest file in the manifest directory. The runtime reload notices the change and builds a new immutable snapshot
for new sessions; existing live sessions and their transcriber stay on the snapshot
they captured at start. Rollback restores the most recently retired manifest version.

Admin API promotion uses the same validation path with the deployment licence policy and
configured pipeline, and additionally requires the latest recorded gate result for the
exact model id, version and checksum to have passed (`POST /v1/admin/model-evaluations`
records a sanitized gate report; `POST /v1/admin/models/{model_id}/promote` promotes an
inline manifest TOML; `POST /v1/admin/models/{model_id}/rollback` rolls back).
`GET /v1/admin/model-evaluations` and `GET /v1/admin/model-shadows` expose gate and shadow
summaries without transcript content, and shadow runs record safe per-model outcome and
latency summaries. All lifecycle writes require the `settings` admin scope (or `full`) and
write before/after audit entries with the reported panel actor.

Retired weights stay in the verified model cache (whose path includes version and
checksum). On reload, weights no longer in the active snapshot are marked with a
retirement timestamp and are deleted only after the model audit retention period
(`[audit] retention_seconds`, default six years) elapses. Re-activating a version
clears its retirement marker, and active bindings are never pruned.
