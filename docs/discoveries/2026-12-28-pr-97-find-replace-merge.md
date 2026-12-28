# PR #97 merge with find/replace and mode policies

- **Validation composes with modes and find/replace**: `TranscribePolicy::validate()` now
  checks `qa_flag_threshold` alongside prompt, keyterm, find/replace, and mode validation,
  and validates the resolved mode bundle. API request-time validation through
  `validate_policy_json` therefore rejects an invalid QA threshold before queueing work.
- **Main fixture repairs**: PR #86's new live test raced `AuthService::for_local_tests`
  against another test in `live_provisional.rs` before taking the advisory lock; the lock is
  now acquired first. The new find/replace, mode, and postprocess test fixtures also needed
  the QA utterance defaults.
- **OpenAPI/SDK refresh**: Rust utoipa definitions regenerated `openapi/public.json` and
  `src/zod.ts` with modes, find/replace, and QA fields together; `src/api-types.ts` was
  manually patched to match because `openapi-typescript` remains incompatible with the
  repository's TypeScript 7 toolchain.
