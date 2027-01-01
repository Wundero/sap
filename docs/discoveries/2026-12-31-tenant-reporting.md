# Tenant usage and cost reporting (#111)

- **Single shared report query layer.** `sap_store::tenant_reporting` groups
  `usage_records` and `cost_records` directly (not rollups) so tenant filters
  include resource type, recording, user reference, recorded-at watermarks and
  late adjustments exactly. Migration `0051` adds tenant/recorded-at and
  tenant/recording indexes; retention of detail records bounds retroactive
  report depth.
- **Scope and privacy boundary.** App credentials require `metrics:read` and are
  forced to their app; `tenant_admin` credentials require `usage:read` (or
  `metrics:read`) and see all apps in their tenant. Grants are rejected in
  `Caller::reporting_scope`. Cost queries only include `billing_class =
  attributed` and not `admin_only`, and select only `tenant_price_usd`, so raw
  cost, markup, unit prices, price snapshots, idle/overhead/email lines and
  machine names cannot leak. User references join principals only on the row's
  own app.
- **Finality and late corrections.** Original cost rows stay immutable; explicit
  recalculation appends signed adjustments with original `occurred_at` and new
  `recorded_at`. Recording cost status is `provisional` (missing/estimated/
  unpriced), `final` (no adjustments), or `adjusted` (append-only adjustments
  present). Billing imports page by keyset cursor over canonical grouping keys
  and can poll `adjustments_only=true&recorded_from=<watermark>`; CSV returns
  the next cursor in `x-sap-next-cursor`.
- **Dollars-off mode.** Deployment file/env `[reporting] dollars_enabled` and
  runtime setting `reporting.dollars_enabled` disable `/v1/costs` and recording
  cost with `403 dollar_amounts_disabled`; `/v1/usage` stays available. The
  public OpenAPI snapshot was regenerated (also picking up the pre-existing
  `clusterMetrics` route) and `@sam-audio/server-sdk` has typed `reporting`
  methods plus CSV helpers.
