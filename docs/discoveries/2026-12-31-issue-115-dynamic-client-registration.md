# Dynamic OAuth client registration (#115)

- **Registration tokens are per-app and use-limited under a row lock.** RFC 7591
  registration locks the token row and the app row in one transaction, rechecks
  expiry/revocation/uses and token scope/client-type bounds, enforces active
  clients per app and registrations in the last minute, then consumes one use and
  inserts the client atomically. Revoking a token can optionally revoke every
  client linked by `registration_token_id`, including secrets, keys, and tokens.
- **RFC 7592 management uses a separate one-time registration access token.**
  The initial `saprt_` token only authorizes registration; each registered client
  receives a `sapra_` token stored as a SHA-256 hash and used as the Bearer token
  on `GET/PUT/DELETE /oauth/register/{client_id}`. PUT rechecks the original
  registration token's scope/client-type bounds and refuses `client_type`
  changes. Responses return only fields actually registered, and unknown request
  metadata is ignored.
- **Client ID metadata documents are snapshots approved by the tenant.** The URL
  is fetched with the same HTTPS/public-DNS/no-redirect pinning and 64 KiB/5 s
  bounds as JWKS fetching before the client row is created. The metadata URL is
  stored as `external_client_id`; token requests resolve that external id only
  when metadata documents are enabled, and assertions use the URL for `iss`/`sub`.
  Shared-secret auth methods are refused for these clients.
- **Browser flows are refused explicitly.** `/oauth/authorize` returns OAuth
  `unsupported_response_type`; `/oauth/token` gives specific
  `unsupported_grant_type` descriptions for `authorization_code` and
  `refresh_token`; registration rejects non-`client_credentials` grant types,
  non-empty response types, and redirect-oriented metadata.
- **Dynamic clients expire from creation or last use.** Registration sets
  `expires_at` from `SAP_OAUTH_UNUSED_CLIENT_TTL_SECONDS`; issuing a token
  extends it. Expired clients fail authentication immediately even before cleanup,
  and the periodic OAuth cleanup task revokes expired dynamic clients.
- **Schema is migration 0049 only, rebased onto the full stack.** The branch now
  stacks on `mt/12-tenant-apps` with migrations 0037–0048 already present; migration
  0049 adds DCR tables and client columns without touching earlier migrations. Focused
  tests were run against a fresh database created from the branch's embedded
  migrations because the shared dev `sap_test` database had an older migration
  history.
- **SDK generation required the TypeScript 5 workaround again.** The repo's TS 7
  cannot run `openapi-typescript`; the public snapshot and API types were
  regenerated with the temporary TS 5.9.3 environment, then Zod/client generation
  ran normally. Public operations increased from 78 to 88.
