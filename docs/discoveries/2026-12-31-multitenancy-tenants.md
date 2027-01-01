# Multitenancy tenants foundation (#112)

- **Tenant deletion keeps a tombstone tenant row in `deleting`**: existing `usage_events`,
  `quota_usage`, `quota_reservations`, and `model_audit_records` reference the tenant id,
  so removing the row would either violate FKs or require copying billing history. The
  tenant row remains addressable in `deleting`; only apps, principals, credentials, and
  content are removed. Existing usage/billing rows survive because migration 0037 drops
  the app FKs from `usage_events` and `quota_reservations`.
- **Storage deletion precedes the database transaction**: `begin_tenant_deletion` marks
  the tenant deleting and returns every audio object and session-chunk key. The API
  removes those bytes first, then `finish_tenant_deletion` verifies the key set has not
  changed before deleting rows. Any storage or DB failure leaves the tenant in `deleting`
  with content intact, so retrying `DELETE /v1/admin/tenants/{id}` is safe.
- **Suspension uses database state, not process-local events**: tenant state is joined
  during API-key, OIDC, grant, and live-ticket authentication. Live WebSocket loops poll
  `tenant_is_active` on their existing tick and close with `tenant_inactive`; worker claim
  queries join `tenants.state = 'active'`, and `reserve_quota_in_tx` rejects non-active
  tenants. This works across replicas without adding shared state to `AppState`.
- **Deployment defaults snapshot from `tenant_default_limits`**: migration 0037 seeds
  finite defaults; `[tenants.default_limits]` or `SAP_TENANT_DEFAULT_LIMITS` can override
  them at startup. `-1` must be set explicitly for unlimited. New tenants copy the rows
  into their own `quota_policies`.
- **Existing databases use checksum-bound migrations**: the local `sap` test database had
  older migration history and failed with `VersionMismatch(11)`. Tests should use a fresh
  `TEST_DATABASE_URL` database for this stack.
