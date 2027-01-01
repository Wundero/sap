# Admin API core (#117)

- **Legacy sysadmin keys are full access by empty scope**: `api_keys.scopes = '{}'` on an
  existing `sysadmin` key remains full access. New admin credentials store one of
  `read_only`, `billing`, `tenants`, `settings`, `full`; `full` cannot be mixed with narrower
  scopes, and only `full` satisfies admin credential management. App/tenant key validation
  still rejects admin scope names because they are not in `all_scopes()`.
- **Reported actor is audit-only**: the trusted panel sends `X-Sap-Actor`; middleware trims
  and validates 1..=512 characters and stores it on the authenticated `Caller`, never in the
  authorization decision. `admin_audit` records `actor_key_id` plus `reported_actor` and an
  optional `tenant_id` filter column; existing rows remain readable with null values.
- **Admin audit privacy is read-time sanitised**: write-side audit entries store only safe
  internal IDs, states, scopes, limits, and tenant names. `GET /v1/admin/audit` passes every
  stored detail payload through an allowlist sanitiser anyway, which also strips legacy app
  names, OIDC subjects, URLs, and secrets. Model audit admin reads omit subject/reason hashes
  and keep only allowlisted inference parameters.
- **Allowlist test covers response schemas recursively**: a unit test walks all admin OpenAPI
  response references and fails if a reachable schema has properties not listed in
  `ADMIN_RESPONSE_FIELDS`, or if the registry has stale entries. Representative integration
  assertions check app names, OIDC subjects, user references, secrets, prompts, hints, and
  keyterms never appear in admin responses or audit reads.
- **App deletion is intentionally guarded**: deleting an app removes its credentials,
  destinations, speaker sources, and app/user quota rows, then relies on foreign keys to
  reject apps with existing content with `409`. This avoids orphaning audio or silently
  deleting transcript data through a config endpoint.
- **Separate admin listener is opt-in**: `router_with_inventory` still returns the combined
  same-listener router. `SAP_ADMIN_BIND`/`[server] admin_bind` switches the main listener to
  `router_without_admin` and starts `admin_router` on the private address. The two bind
  addresses must differ, and disabled-auth mode requires both to be loopback.
- **Timestamp filters bind as text then cast**: sqlx without the chrono feature cannot bind
  `&str` directly against a `timestamptz` comparison parameter, so admin/model audit time
  filters use `$n::text::timestamptz`.
- **Admin client is generated separately**: `packages/sap-admin-sdk` ships its own
  `openapi/admin.json`, standalone TypeScript type generator, generated low-level client,
  and a server-side `createAdminClient` wrapper that injects bearer auth and `X-Sap-Actor`.
  The public SDK documents and generated files are unchanged.

- **OAuth clients/tokens are left additive**: no second client model or table was invented.
  The admin resources cover existing OIDC identity mappings; OAuth client/token admin CRUD
  belongs to the OAuth slice once its client credential model exists.
