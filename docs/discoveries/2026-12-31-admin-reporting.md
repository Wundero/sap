# Admin usage, cost and performance reporting (#110)

- **Rollups carry admin filters:** migration 0050 extends `usage_rollups` with
  `resource_kind`, `model` and `machine`, rebuilds rollups from retained usage detail,
  adds `estimated` to `cost_records`, and adds `cost_rollups` maintained by triggers on
  insert/update/delete. Usage and cost reports filter and group from rollups only;
  existing rollups are rebuilt once in the migration because this stack does not
  migrate long-lived deployments.
- **Hourly/daily bases, monthly views:** hourly reports use hour rollups; daily and
  monthly reports use day rollups and aggregate months with `date_trunc('month', ...)`.
  Cursors are base64 JSON carrying the last time bucket and ordered group values, so
  paging is keyset-stable over time and group dimensions and does not skip rows that
  share a bucket.
- **Raw, markup and tenant price stay separate:** cost responses expose exact decimal
  strings for raw cost, markup and tenant price plus attributed/overhead/idle raw
  breakdowns. Admin-only idle/overhead lines have zero markup and tenant price but are
  included in raw grand totals. `costs/overhead` reports every overhead cause plus
  `idle`; deployment-wide rows (idle/shared service) have a null tenant id and are
  excluded by a tenant filter.
- **Indicators:** usage marks rows/indicators estimated when quality is estimated.
  Cost/machine/overhead indicators mark estimated and unpriced records and treat
  provisional rows (and reports over an open current window) as settling. Responses
  contain only internal IDs, model/machine labels and safe telemetry labels; app names,
  tenant names, recording titles and user references are never selected or exported.
- **Performance combines replicas correctly:** `/v1/admin/performance` reads durable
  `performance_minute_summaries`, sums counts/sums and element-wise histogram bucket
  counts in SQL grouped by service/metric/labels, then interpolates percentiles from
  the combined histogram. It does not average per-replica percentiles. Capacity combines
  current queue depths, latest machine heartbeats and active work leases.
- **Known limits:** performance series are not cursor-paginated (they aggregate by
  metric/labels and optional time step); CSV export is implemented for usage, cost,
  machine and overhead reports, not the multi-section performance report. Machine and
  overhead endpoints use hourly rollups/reconciliations; long-range machine reports
  therefore scan one row per machine-hour, which remains bounded for a year per
  machine. Percentiles are histogram estimates (bounded by the shared latency buckets),
  not exact order statistics.
