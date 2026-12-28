# Discoveries — PR #98: Add the model evaluation gate, golden set and shadow mode

## Evaluation gate, golden set, and shadow mode (issue #37)

- **Golden set commit is the manifest byte digest, not only its version string**:
  `sap-asr-eval run` and `e2e` record `corpus_commit = sha256(manifest bytes)` on each
  saved run, and `sap eval` refuses candidate/current runs whose version or commit
  differs from the golden manifest. Golden-set validation rejects non-permissive or
  unverified licenses, missing attribution or source records, disallowed evaluation
  use, and clinical audio without synthetic/acted provenance. The checked-in
  `golden-v1` set uses CC BY 4.0 FLEURS/AMI plus acted-mock PriMock57.
- **Clinical entity recall uses explicit tags with a deterministic fallback**:
  items may declare `clinical_entity` tags; otherwise clinical domains extract a
  small vocabulary (for example `chest pain`, `headache`) and dosage patterns
  (`<number> <unit>`). Unmeasured threshold slots fail closed rather than passing.
- **Shadow selection is deterministic per session and model**: `share` is validated
  in `0.0..=1.0` (default `1.0`) and hashed from the session key/model id, so retries
  and reconnects stay in one arm. Shadow stages are built through the same backend
  factory and chunking path as primary ASR, are filtered by session compliance, and
  run as detached tasks after the primary transcript is committed. Shadow errors are
  logged only and cannot modify primary output.
- **Promotion/rollback rewrites the active manifest file and records history in
  Postgres**: `model_versions` stores immutable manifest TOML plus active/retired
  timestamps; `sap models promote|rollback` atomically rewrites the active manifest
  for the model so the runtime reload takes effect for new sessions only. Live
  sessions now keep the transcriber snapshot captured at start instead of swapping
  mid-session.
- **Retired weights are marked and pruned only after audit retention**: the runtime
  writes `.retired_at` next to cached weights removed from a new snapshot; active
  bindings clear the marker (covering rollback), and the retention worker prunes
  retired cache directories only once `audit.retention_seconds` has elapsed.
