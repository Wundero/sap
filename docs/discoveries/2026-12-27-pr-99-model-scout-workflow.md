# Discoveries — PR #99: Weekly model scout workflow

## Weekly model scout workflow (issue #38)

- **Hugging Face LFS metadata provides deterministic checksums**: the model file tree
  endpoint (`/api/models/{id}/tree/main?recursive=true`) returns `lfs.oid` as a
  SHA-256 digest and `size` for weight files, so the scout does not download weights
  to compute checksums. It picks the largest weight file with an LFS digest and
  marks the candidate for review when only a single-file checksum is available.
- **Deterministic fields are computed before drafting and never overwritten**: the
  architecture classifier reads `config.json`/tags, licence resolution reads
  `cardData`/tags against the checked-in table, and weights come from the HF tree.
  The AI request has only `model`, `temperature` and two messages (no tools,
  functions or tool choice), wraps model-card text as untrusted data, and only
  supplies descriptive fields; a failed/missing AI call leaves `# UNKNOWN` markers
  while still opening the candidate PR.
- **Publishing is idempotent through branch/issue markers**: open PRs on the scoped
  branch are reused, unsupported-architecture issues use an HTML marker so one
  issue stays open per architecture, and the weekly digest uses a date marker.
  Snapshot changes go through their own PR because nothing is merged
  automatically; a second scan against the updated snapshot is a no-op. If a
  candidate manifest already matches the base branch (for example after a human
  merged the candidate PR but not the snapshot PR), the publisher skips the empty
  commit and PR instead of aborting.
- **Read and write permissions are split across jobs**: the scan job has only
  `contents: read` (plus the optional AI secret), while the publish job alone has
  repository write permissions and uses `gh auth setup-git` because checkout sets
  `persist-credentials: false`. Actions remain pinned to commit SHAs.
- **Verification gap**: offline unit tests cover scanning fixtures, deterministic
  classification/licences/checksums, AI request/fallback behavior, digest and
  idempotent publishing (including skipping an identical candidate manifest).
  Real GitHub Actions execution, live HF/GitHub API calls and a live AI provider
  call were not exercised in this environment.
