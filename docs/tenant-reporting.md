# Tenant usage and cost reporting (#111)

Public tenant reporting exposes durable usage and tenant-priced cost records
without admin-only data. The routes are documented in the public OpenAPI
document and wrapped by `@sam-audio/server-sdk`.

## Endpoints and authorization

- `GET /v1/usage` returns grouped tenant usage quantities.
- `GET /v1/costs` returns grouped costs at the tenant price, including markup.
- `GET /v1/recordings/{recording_id}/cost` returns one recording's current
  finality status, tenant price and append-only adjustments.

App credentials require the `metrics:read` scope and are always bounded to
their own app. A `tenant_admin` credential with `usage:read` (or
`metrics:read`) sees every app in its tenant. The tenant API returns the
app-scoped user reference alongside the internal user id only for the app that
owns that user; the same reference in another app is a different user.
Delegated `sapg_` grants, viewers without scopes, admin credentials and
cross-tenant credentials cannot use these routes. Requests for another
tenant's or app's recording return `404`; using another app id in a filter as
an app credential returns `403`; invalid filters return `400`.

## Filters, time steps and groupings

Both report endpoints accept:

- `from` / `to`: occurrence-time bounds (`from` inclusive, `to` exclusive,
  RFC 3339). For adjustments, this is the time of the usage being corrected.
- `recorded_from` / `recorded_to`: recorded-time bounds (when the fact or
  adjustment was written). Use these to find late corrections.
- `app_id`, `user_id` (internal UUID), `user_reference`, `recording_id`,
  `resource_type`, `operation`.
- `adjustments_only=true`: only signed cost adjustments or usage corrections.
- `step=hour|day|month`: UTC time bucket size (default `day`).
- `group_by`: comma-separated `time`, `app`, `user`, `recording`,
  `resource_type` (default `time`). Grouping keys are ordered canonically as
  listed.
- `limit`: `1..=1000` (default `100`), `cursor`, and `format=json|csv`.

`resource_type` is a usage dimension (for example `gpu_seconds`,
`byte_hours`, `network_bytes`) on `/v1/usage` and a cost category (`gpu`,
`cpu`, `ram`, `disk`, `object_storage`, `network`, `external_service`,
`email`) on `/v1/costs`; the cost filter also accepts a dimension name. Cost
grouping by resource type returns the category.

Usage report rows include `bucket_start`, optional `app_id`, `user_id`,
`user_reference`, `recording_id` and `resource_type` (present when grouped),
net `quantity`, signed `adjustment_quantity`, `adjustments_count`,
`estimated` and `latest_recorded_at`. The response also reports
`dollars_enabled`.

Cost report rows include the same grouping fields plus exact-decimal string
`quantity`, `amount_usd` (tenant price including markup and signed
adjustments), `adjustments_usd`, `adjustments_count`, `provisional`,
`unpriced` and `latest_recorded_at`.

## Tenant pricing and privacy

Costs are returned only from billable attributed lines (`billing_class =
attributed`, `admin_only = false`). The API never returns raw cost, markup
amount or percentage, unit prices, price snapshots, idle cost, overhead/email
lines, machine names, model internals, recording titles or another tenant's
data. `amount_usd` is always the snapshotted tenant price (`raw + markup`).
Usage reports return only tenant-billable usage and exclude shared overhead.

## Finality and adjustments

A recording cost has one of these statuses:

- `provisional`: no cost yet, or any included line is estimated/unpriced or
  otherwise not final.
- `final`: every included line is final and no adjustment has been appended.
- `adjusted`: at least one correction adjustment was appended after the
  original cost rows.

Original cost rows are immutable. Explicit audited recalculation appends
signed adjustment rows linked to the original, preserving their original
`occurred_at` and recording a `recorded_at` when the correction was written.
`/v1/recordings/{recording_id}/cost` reports the original total, signed
adjustment total, current total and each adjustment's `recorded_at`,
`occurred_at`, `amount_usd`, `reason` and `resource_type`. The status changes
from `final` to `adjusted` only through these visible adjustments.

To find late corrections for billing, query `/v1/costs` with
`adjustments_only=true&recorded_from=<watermark>` (or `/v1/usage` for usage
corrections) and group by recording/time or export CSV. Keep the previous
watermark and advance it only after processing a page.

## Cursors and CSV

Report responses use stable keyset cursors over the canonical grouping keys
(no offset paging). `next_cursor` is opaque and bound to the endpoint, caller
scope, filters, grouping and step; reusing it with a changed query or another
tenant/app returns `400`. JSON responses are `{ "rows": [...],
"next_cursor": ..., ... }`.

`format=csv` returns `text/csv` with a fixed header, RFC 4180 quoting and a
`Content-Disposition: attachment` filename. When more rows exist, the next
cursor is returned in the `x-sap-next-cursor` response header. CSV columns
contain only tenant-safe fields; cost CSV has no raw/markup/machine columns.

## Usage-only deployments

Set `[reporting] dollars_enabled = false` in the deployment file,
`SAP_REPORTING_DOLLARS_ENABLED=false`, or the runtime setting
`reporting.dollars_enabled` to turn off dollar amounts. In that mode
`GET /v1/usage` continues to work and returns `dollars_enabled: false`, while
`GET /v1/costs` and `GET /v1/recordings/{recording_id}/cost` return `403`:

```json
{"error":"dollar_amounts_disabled","message":"dollar amounts are disabled on this deployment; use /v1/usage"}
```

The default is enabled (`true`).

## Server SDK

```ts
const usage = await client.reporting.usage({
  from: "2026-03-01T00:00:00Z",
  to: "2026-04-01T00:00:00Z",
  groupBy: ["time", "app"],
  step: "day",
});
const costs = await client.reporting.costs({ groupBy: "resource_type", limit: 100 });
const cost = await client.reporting.recordingCost(recordingId);
const csv = await client.reporting.costsCsv({ adjustmentsOnly: true, recordedFrom: watermark });
const next = csv.headers.get("x-sap-next-cursor");
```

## Limits

Reporting queries read durable detail records (`usage_records` and
`cost_records`) so grouping/filtering by resource type, recording and late
adjustments is exact; detail retention therefore bounds how far back reports
and billing imports can query. Idle/overhead admin reporting is intentionally
separate (#110). Totals are exact decimal strings on costs; no display
rounding is performed by the API.
