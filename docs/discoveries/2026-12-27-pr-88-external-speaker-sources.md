# External API and Postgres speaker sources (PR #88, issue #53)

- **Named-source configuration keeps credentials out of policies**: sysadmins define
  `[speaker_sources.sources.<name>]` API/Postgres entries in server config and allow
  them per app in `app_speaker_sources`; job policies store only source name and bounded
  user ids (max 100). `NamedSpeakerSource` uses `deny_unknown_fields`, so legacy
  per-request URL/connection/table fields are rejected at request creation, and the
  policy is normalized before persistence. Credentials never enter Postgres policy rows,
  API responses, audit details or error strings. Source configuration tables also reject
  unknown fields so typos cannot silently fall back to defaults.
- **One `SpeakerSource` trait, three implementations**: stored speakers reuse the
  existing enrollment embeddings; external API and Postgres sources decode and embed
  snippets at match time without writing back. Missing rows/404s/undecodable or
  oversized snippets are skipped and recorded in `Transcript.skipped_speaker_ids` only
  when a requested id produced no usable candidate; unrestricted stored-speaker matching
  omits empty-embedding entries silently rather than reporting them as skipped.
- **External snippets follow #35 compliance**: every external source resolves a
  `ComplianceDeclaration` conservatively as remote (`open`, retained, foreign) unless
  declared otherwise, is checked for audio and embeddings at request validation and
  worker execution, and bypasses the snippet cache when the session requires zero
  retention. The process-memory cache is keyed by tenant/app/source/user, bounded and
  expiring; `Cache-Control` `no-store`/`no-cache`/`max-age`/`must-revalidate` is respected
  with the configured two-hour default.
- **SSRF and SQL hardening**: API config rejects URL credentials/query/fragment,
  allowed hosts must include the base host (defaulting to it), fetches restrict requests
  to configured approved hosts with path-encoded user ids, disable redirects and proxies,
  and bound time and response bytes (10 MiB). Postgres identifiers use the strict allowlist
  and double quoting, values are bound, connections are ephemeral and run in
  `SET TRANSACTION READ ONLY` with statement/query timeouts. Transaction setup, query
  streaming and rollback are all bounded by timeouts, with per-snippet and aggregate
  byte caps on streamed Postgres rows.
- **Cache expiry hardening**: cache TTLs are capped at 24 hours for configuration and
  `Cache-Control` responses, and `SnippetCache` uses checked `Instant + Duration` addition
  so an extreme server `max-age` or configured TTL skips caching instead of panicking an
  abort-on-panic worker.
- **Migration numbering**: main owns `0028_processing_stage_results`,
  `0029_rolling_correction`, and `0030_live_provisional_tracks` (with `0031` claimed by
  an in-flight branch), so the speaker-sources allowlist table is migration
  `0032_speaker_sources.sql`.
- **Validation note**: verified on a fresh Postgres database with
  `cargo test -p sap-processing`, `cargo test -p sap-server --lib`,
  `cargo test -p sap-server --test speaker_sources --test openapi_routes`,
  `cargo clippy -p sap-processing -p sap-server -p sap-candle -p sap-asr-eval -p sap-e2e --all-targets -- -D warnings`,
  `cargo fmt --check` on those packages, and the server SDK `bun test`,
  `bun run typecheck`, and generated-client contract tests.
