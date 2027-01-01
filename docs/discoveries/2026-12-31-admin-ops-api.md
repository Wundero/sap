# Admin operations API (#117/#120)

- **Migration `0039` adds only evaluation and shadow result storage**: `model_evaluations`
  stores sanitized gate outcomes (`passed`, golden identity, missing counts and metrics)
  and `model_shadow_results` stores safe per-model shadow outcome, latency and utterance
  count with optional session/job IDs. No job, queue, worker,
  model-version or cluster read needed a schema change; those read existing rows and
  cluster state directly. Shadow runs now record their summary from the detached task
  without storing transcript text or raw error messages.
- **Admin promotion fails closed on the evaluation gate**: the admin promote route parses
  and validates the inline manifest, validates it against the configured pipeline and
  deployment licence policy, then requires the latest evaluation record for the exact
  model id, version and checksum to have passed before rewriting the active manifest file
  and `model_versions` row. The existing CLI lifecycle helper is unchanged; the API uses
  a new `promote_manifest` helper with the same atomic file/DB transaction.
- **Ops reads use the `settings`/`read_only` scope boundary**: read endpoints accept
  `read_only`, `settings`, `full`, or legacy unscoped sysadmin keys; eval recording,
  promotion and rollback accept `settings`, `full`, or legacy keys. All new response
  schemas are in `ADMIN_RESPONSE_FIELDS`; job reads select explicit columns and never
  return policy, user references, raw `last_error`, results or transcript rows.
- **Model list combines runtime and stored state**: `GET /v1/admin/models` merges
  configured runtime manifests with `model_versions` rows so a deployed model appears even
  before promotion history exists, while versions stay in the existing lifecycle table.
- **Evaluation/shadow writes are intentionally small**: `POST /v1/admin/model-evaluations`
  accepts only sanitized gate fields (no free-form failure detail), and shadow results are
  emitted by the server when shadow transcription completes or fails. Storage is additive
  and stays independent of the parallel settings slice.
