# PR #97 main merge: agreement scores on the updated platform

- **OpenAPI moved to utoipa while this PR was open**: main replaced the manual JSON
  document builders with utoipa path/schema derives. `TranscriptContestedSpan` is now a
  `ToSchema` domain type registered as `sap_domain::ContestedSpan`, and the utterance QA
  fields are marked required in the generated schema while keeping serde defaults for
  legacy transcripts. `Policy`/`PolicyInput` schemas advertise `qa_flag_threshold`.
- **SDK generation split**: `bun run generate:openapi` and `generate:zod` regenerate the
  public OpenAPI document and zod schemas from the Rust definitions. `generate:api`
  (`openapi-typescript` 7.13) crashes against the repository's TypeScript 7.1.2 toolchain
  (`ts.factory` is unavailable), so `src/api-types.ts` was synced manually to match the
  regenerated `openapi/public.json`; the server SDK tests, typecheck, lint, and zod check
  pass.
- **QA threshold validation composes with newer policy handling**: per-request
  `qa_flag_threshold` validation now runs after rolling-correction policy normalization and
  before compliance resolution on jobs, sessions, conversations, recordings, and
  transcribe-again requests. The worker remains a defense-in-depth check.
- **Word IDs and correction events**: main added stable `Word.id` values and rolling
  correction spans. New utterance/word/captured-transcript fixtures in main and the merged
  branch needed the QA defaults and fresh UUIDs; existing ROVER spacing/margin behavior and
  diarization span remapping remain intact.
