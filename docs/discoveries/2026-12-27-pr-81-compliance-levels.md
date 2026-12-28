# Discoveries — PR #81: feat(compliance): enforce compliance levels with session overrides

## Compliance levels and per-session overrides (issue #35)

- **Compliance metadata lives on every model manifest**: `[compliance]` declares a
  backend's `level`, `zero_retention`, and `foreign_residency`. Remote backend defaults
  are conservative (`open`, retained, foreign) so existing manifests without the table
  do not accidentally pass strict sessions; `native`/`onnx` default to `local`.
- **Levels carry implicit qualifiers, and sessions may tighten or override them**: `local`
  and `private` require zero retention and no foreign residency; `baa` permits retention
  but not foreign residency; `open` permits both. A session may always tighten; any
  looser level or qualifier needs `compliance:override` and a reason when configured.
  `loosest_level` is a hard ceiling for both levels and qualifiers, even for override
  keys. The resolved requirements are
  written back into `policy.compliance` so jobs, live sessions, and the audit trail
  (#36) all see the same effective policy.
- **Filtering happens per session snapshot, not by dropping stages**: `ValidatedPipeline::permit`
  filters multiple ASR slots down to permitted models, but an ASR or diarization stage
  with no permitted backend is a hard error at session start/job execution. Filtered
  snapshots are cached per requirement set and tagged with the manifest stamp so an
  in-flight build from an old snapshot cannot be served after a reload.
- **Legacy HTTP endpoints are treated as open**: `[worker]` ASR URLs and `embedding.url`
  have no manifest compliance declaration, so strict sessions reject them instead of
  guessing they are private. Operators who need a strict level must move those backends
  onto manifests with explicit retention/residency declarations.
- **Other data categories share the same check**: `RuntimeCompliance` carries profiles
  for embeddings, rescorers and shadow models and exposes `check_backend` with
  `ComplianceData` variants so later stages (#37/#53) enforce the same session
  requirements for audio, hints, transcripts, embeddings, rescorers and shadow models.
- **Test database note**: the pre-existing local `sap_test` database was stuck at
  migration 11 with a legacy row lacking `tenant_id`; compliance integration tests were
  verified against a fresh `sap_issue35_test` database instead of mutating the shared one.
