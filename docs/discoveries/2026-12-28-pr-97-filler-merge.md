# PR #97 merge with filler filtering and audit changes

- **Policy defaults and validation**: manual `TranscribePolicy::default()` needed the QA
  threshold default; mode/channel speaker and filler settings coexist with the QA range
  check in `validate()`.
- **Merge fixture repairs**: main's new name-replace, speaker-label, worker, and e2e
  scenario fixtures needed QA utterance defaults; `sap-e2e` also needed the new `audit`
  `AppState` field and the added `pipeline`/`audit_sinks` worker arguments. Client SDK
  generated API types and Zod schemas were refreshed from the merged public OpenAPI spec.
- **Generated SDK parity**: the client SDK now mirrors the server SDK's API types file and
  regenerates Zod from the server OpenAPI document, satisfying the cross-SDK contract tests.
