# Tenant management public API (#113)

- **Tenant credentials are bounded by their own scopes.** App key scopes and OAuth
  client `allowed_scopes` must be app scopes present on the calling `tenant_admin`
  credential; granting a missing scope returns `403`. A tenant credential with only
  `apps:manage` can create viewer keys but no scoped member keys, and a credential
  without `compliance:override` cannot create a client carrying it. Storage
  destinations and speaker sources remain read-only to tenants and are granted only by
  sysadmins.
- **Tenant routes reject every non-tenant-admin credential explicitly.**
  `require_tenant_admin` requires role `tenant_admin`, a tenant id, no app id, no
  grant, and not an OAuth token, then checks the route's scope. App API keys and OAuth
  access tokens are rejected even if a malformed app credential contains a tenant scope.
- **Migration 0048 only adds app concurrency and tenant idempotency state.** The
  rebased admin API already added `admin_audit.tenant_id` in migration 0038, so 0048
  adds `apps.updated_at`/`version` for conditional `PATCH` and a separate
  `tenant_idempotency_records` table (the existing `idempotency_records` primary key
  requires an app FK, and null `app_id` values do not conflict). Tenant and admin
  actions both write `admin_audit` rows through the shared `NewAdminAudit` shape with
  `tenant_id`, credential id, and reported actor, so tenant history includes sysadmin
  changes and parent admin audit reads keep their schema.
- **Deletion verifies storage before rows and requires the exact app id.** The impact
  endpoint reports removed resources; `DELETE /v1/apps/{app_id}` requires
  `{"confirm":"<app_id>"}`. Like tenant deletion it deletes storage keys first, retries
  on a changed key set, then removes rows in dependency order; usage, billing, model
  audit, and admin audit rows remain addressable.
- **OAuth client management reuses the parent model, including `aws_role`.** Tenant
  OAuth creation/rotation uses the shared prepared-client validation and preserves
  `aws_role_arn` mappings; rotations reject workload/aws_role clients the same way as
  the admin API. Tenant scopes remain bounded by the calling credential.
- **Secret-bearing idempotent responses are encrypted.** The idempotency confidentiality
  check treats a JSON `key` field as secret, covering `CreatedKey` responses in
  addition to `secret`/`token`/`ticket`. Without `SAP_WEBHOOK_ENCRYPTION_KEY`, an
  idempotent create that returns a key or client secret fails closed and rolls back,
  matching existing grant/webhook behavior.
- **SDK generation still needs the TypeScript 5 workaround.** The workspace TypeScript
  7 cannot run `openapi-typescript`; the public snapshot and API types were regenerated
  with a temporary TypeScript 5.9.3 environment, then the Zod and generated client
  scripts ran normally. Public operation count is 78 with 68 SDK wrappers and 10
  explicit low-level exclusions.
