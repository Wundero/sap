# Weekly model scout

The model scout runs every Monday at 06:00 UTC (and on manual dispatch) to surface
new speech models without hand-checking Hugging Face or release pages. It only
opens review artifacts — it never evaluates, promotes or merges a model.

## What each run does

1. **Scans sources.** It checks configured Hugging Face models, authors and search
   queries, selected GitHub repositories' latest releases, and any configured
   leaderboard JSON endpoints.
2. **Compares with the checked-in snapshot** at
   [`scripts/model_scout_snapshot.json`](../scripts/model_scout_snapshot.json).
   Already-seen model ids, releases and leaderboard rows are ignored, so a second
   scan against the updated snapshot is a no-op.
3. **Classifies deterministically.** Architecture comes from Hugging Face
   `config.json` (`architectures` / `model_type`) and tags, matched against
   `supported_architectures` in
   [`scripts/model_scout_config.json`](../scripts/model_scout_config.json).
   Licences come from HF `cardData`/`license:` tags and the checked-in `licenses`
   table. Weight checksums come from the largest weight file in the HF file tree
   that publishes an LFS SHA-256. None of these values are AI-generated.
4. **Drafts descriptive fields with AI.** Only `name`, `languages`, `streaming`,
   `word_timestamps` and `language_detection` are drafted. The request contains
   no tools, functions or tool choices, and the model card is wrapped and labelled
   as untrusted data that must not be followed. Deterministic fields always
   overwrite anything the model returns. If the call is unconfigured, fails or
   returns invalid JSON, the PR is still opened and those fields are marked
   `# UNKNOWN: AI drafting failed` in the manifest and PR body.
5. **Opens review artifacts:**
   - Supported architecture: one candidate manifest PR per model under
     `models/candidates/<model>.toml`, with source URL, deterministic licence and
     checksum, and any unknown fields marked for review.
   - Unsupported architecture: one issue per architecture (grouping all new
     models of that architecture), using an HTML marker so the workflow does not
     open duplicates while the issue is open.
   - Weekly digest issue covering candidate PRs, unsupported architectures,
     releases, licence reviews (unknown or non-commercial licences), leaderboard
     changes and scan warnings. It is also written to the Actions job summary.
   - Snapshot PR adding newly seen models, releases and leaderboard values. A
     human must merge it before those items are considered seen.

No step calls `sap eval`, `sap models promote`, `gh pr merge`, auto-merge, or any
other evaluation/promotion action.

## Configuration

`scripts/model_scout_config.json` controls sources and deterministic policy:

- `huggingface.models`, `huggingface.authors`, `huggingface.queries`: explicit ids,
  authors, or HF API search parameters. `pipeline_tags` filters discovered models;
  `limit` caps each source list.
- `github_releases`: repositories whose latest non-draft release is watched.
- `leaderboards`: optional list of JSON endpoints. Supported shapes are a
  datasets-server `{ "rows": [{ "row": {...} }] }` response, a list of row
  objects, an `entries` list, or a `{name: score}` mapping. `name_field` and
  `score_field` select columns (defaults `model` and `wer`); `enabled: false`
  temporarily disables an entry. The default config has no leaderboard because
  endpoints should be explicitly reviewed.
- `supported_architectures`: canonical key, aliases, backend, protocol, stages,
  and optional compliance declaration used to render candidate manifests.
- `licenses`: normalized source license id to SPDX id and `commercial_use`.
  Unknown or unlisted licences become `UNKNOWN`/`not_allowed` and a licence review.
- `ai`: endpoint default, model and card truncation length.

Workflow secrets and variables:

- `MODEL_SCOUT_AI_API_KEY` (or local `OPENAI_API_KEY`): optional. Without it the
  scan still succeeds and marks drafted fields unknown.
- `MODEL_SCOUT_AI_BASE_URL`, `MODEL_SCOUT_AI_MODEL` (vars; local env overrides):
  OpenAI-compatible endpoint and model. Any response is validated as JSON before
  use.
- `HF_TOKEN`: optional Hugging Face token for gated/rate-limited requests.

## Running locally and testing

Scan offline-safe logic or run a real dry scan without opening anything:

```bash
python3 scripts/model_scout.py scan \
  --config scripts/model_scout_config.json \
  --snapshot scripts/model_scout_snapshot.json \
  --output-dir /tmp/model-scout-out --no-ai
python3 -m unittest discover -s scripts -p 'test_*.py' -v
```

The workflow splits read-only scanning from publishing. The scan job has
`contents: read`, runs deterministic code plus the optional AI call, and uploads
a plan artifact. The publish job alone receives `contents: write`,
`pull-requests: write` and `issues: write` to push scoped branches, open PRs and
issues, and update the weekly digest. Actions are pinned to commit SHAs.

## Review notes and limits

- Candidate manifests are candidates only. The S3 weight URI is a deterministic
  target location; mirror weights into the bucket and verify the checksum before
  promotion, then run the golden evaluation gate in
  [model-evaluation.md](model-evaluation.md).
- Multi-file models: the deterministic checksum is for the largest weight file
  with an LFS SHA-256. If weights are packed into a single archive, update the
  manifest checksum after packing and confirm it matches the S3 object.
- The leaderboard config is empty by default; configure an endpoint to have the
  digest report added/changed/removed rows.
- Snapshot and candidate PRs are never merged automatically. The weekly workflow
  requires human review to keep `main` authoritative.
- If a candidate manifest already matches the base branch (for example after the
  candidate PR was merged but the snapshot PR was not), the publisher skips that
  candidate's empty commit and PR instead of failing; the remaining artifacts are
  still created.
