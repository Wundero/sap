import Link from "next/link";
import {
  formatNumber,
  formatSeconds,
  formatTimestamp,
  formatUsd,
  canAccessExport,
  parseRangeFilters,
  type SearchParams,
} from "@/lib/reporting";
import { createPanelAdminClient } from "@/lib/server/admin-client";
import { requirePageSession } from "@/lib/server/page-session";
import { loadReport } from "@/lib/server/reporting";
import {
  CsvExportLink,
  EmptyState,
  FilterActions,
  PageHeader,
  ReportError,
  ReportIndicators,
  Section,
  StatCard,
  TableHead,
  TableWrap,
  Td,
  TextFilter,
  Th,
  IdValue,
} from "@/components/report-ui";

export const dynamic = "force-dynamic";

export default async function OverviewPage({
  searchParams,
}: {
  searchParams: Promise<SearchParams>;
}) {
  const session = await requirePageSession();
  const params = await searchParams;
  const range = parseRangeFilters(params);
  const canExport = canAccessExport(session.role, "costs");
  const retryHref = range.from || range.to
    ? `/?${new URLSearchParams({
        ...(range.from ? { from: range.from } : {}),
        ...(range.to ? { to: range.to } : {}),
      }).toString()}`
    : "/";
  const client = createPanelAdminClient(session);
  const query = {
    from: range.from || undefined,
    to: range.to || undefined,
  };
  const [costs, performance] = await Promise.all([
    loadReport(() =>
      client.listAdminCosts({
        query: {
          ...query,
          group_by: ["tenant"],
          step: "day",
          limit: 10,
        },
      }),
    ),
    loadReport(() =>
      client.getAdminPerformance({
        query,
      }),
    ),
  ]);

  const perf = performance.ok ? performance.data : null;
  const capacity = perf?.capacity;
  const pending = capacity?.queues.reduce((sum, queue) => sum + queue.pending, 0) ?? 0;
  const leased = capacity?.queues.reduce((sum, queue) => sum + queue.leased, 0) ?? 0;
  const oldestPending = capacity?.queues.reduce<number | null>((max, queue) => {
    if (queue.oldest_pending_seconds === null) return max;
    return max === null ? queue.oldest_pending_seconds : Math.max(max, queue.oldest_pending_seconds);
  }, null);
  const queueDelayP95 = perf?.queue_delay.reduce<number | null>((max, row) => {
    return max === null ? row.p95_seconds : Math.max(max, row.p95_seconds);
  }, null);
  const queueDelayValue =
    oldestPending !== null
      ? formatSeconds(oldestPending)
      : queueDelayP95 !== null
        ? formatSeconds(queueDelayP95)
        : "—";
  const errorCount = perf?.errors.reduce((sum, row) => sum + row.count, 0) ?? 0;

  return (
    <div className="space-y-6">
      <PageHeader
        title="Overview"
        description="Deployment spend, idle and overhead cost, active work, queue delay and errors. Figures come from the admin reporting API."
      />

      <form method="get" action="/" className="grid gap-3 rounded-xl border p-3 sm:grid-cols-3">
        <TextFilter
          id="overview-from"
          name="from"
          label="From (RFC 3339)"
          defaultValue={range.from}
          placeholder="2026-03-01T00:00:00Z"
        />
        <TextFilter
          id="overview-to"
          name="to"
          label="To (RFC 3339)"
          defaultValue={range.to}
          placeholder="2026-04-01T00:00:00Z"
        />
        <div className="flex items-end">
          <FilterActions clearHref="/" />
        </div>
      </form>

      {costs.ok ? (
        <section className="space-y-3" aria-labelledby="overview-spend">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <h2 id="overview-spend" className="text-lg font-semibold">
              Spend
            </h2>
            <div className="flex flex-wrap items-center gap-2">
              <ReportIndicators indicators={costs.data.indicators} />
              {canExport ? (
                <CsvExportLink
                  href={`/api/admin/export/costs?${new URLSearchParams({
                    ...(range.from ? { from: range.from } : {}),
                    ...(range.to ? { to: range.to } : {}),
                    format: "csv",
                  }).toString()}`}
                >
                  Export CSV
                </CsvExportLink>
              ) : null}
            </div>
          </div>
          <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
            <StatCard
              label="Spend (tenant price)"
              value={formatUsd(costs.data.totals.tenant_price_usd)}
              detail={`Raw ${formatUsd(costs.data.totals.raw_cost_usd)} · Markup ${formatUsd(costs.data.totals.markup_usd)}`}
            />
            <StatCard
              label="Idle cost"
              value={formatUsd(costs.data.totals.idle_raw_cost_usd)}
              detail="Admin-only; not billed to tenants"
            />
            <StatCard
              label="Overhead cost"
              value={formatUsd(costs.data.totals.overhead_raw_cost_usd)}
              detail="Failed attempts, shadow models, evaluation, email and shared services"
            />
            <StatCard
              label="Attributed raw cost"
              value={formatUsd(costs.data.totals.attributed_raw_cost_usd)}
              detail={`${formatNumber(costs.data.totals.record_count, 0)} cost records`}
            />
          </div>
        </section>
      ) : (
        <ReportError title="Could not load spend" message={costs.error} retryHref={retryHref} />
      )}

      {performance.ok && perf ? (
        <section className="space-y-3" aria-labelledby="overview-capacity">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <h2 id="overview-capacity" className="text-lg font-semibold">
              Activity and performance
            </h2>
            <ReportIndicators indicators={perf.indicators} />
          </div>
          <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
            <StatCard
              label="Active sessions"
              value={formatNumber(capacity?.active_leases ?? 0, 0)}
              detail={`${capacity?.active_workers ?? 0} active workers · active work leases (sessions and jobs)`}
            />
            <StatCard
              label="Queue delay"
              value={queueDelayValue}
              detail={`${pending} pending · ${leased} leased · ${perf.queue_delay.length} tracked queue series`}
            />
            <StatCard
              label="Errors"
              value={formatNumber(errorCount, 0)}
              detail={`${perf.errors.length} error series in range`}
            />
            <StatCard
              label="Latency series"
              value={formatNumber(perf.latency.length, 0)}
              detail={`${formatNumber(perf.throughput.length, 0)} throughput series`}
            />
          </div>
        </section>
      ) : !performance.ok ? (
        <ReportError
          title="Could not load performance"
          message={performance.error}
          retryHref={retryHref}
        />
      ) : null}

      {costs.ok ? (
        <Section
          title="Cost by tenant"
          description="Tenant ids only; no tenant names, app names, transcripts or user references."
          actions={<Link href="/usage" className="text-xs text-primary underline-offset-4 hover:underline">Open usage and costs</Link>}
        >
          {costs.data.rows.length === 0 ? (
            <EmptyState>No cost rows match these filters.</EmptyState>
          ) : (
            <TableWrap label="Cost by tenant">
              <TableHead>
                <Th>Bucket</Th>
                <Th>Tenant ID</Th>
                <Th>Raw</Th>
                <Th>Markup</Th>
                <Th>Tenant price</Th>
                <Th>Idle</Th>
                <Th>Overhead</Th>
                <Th>Flags</Th>
              </TableHead>
              <tbody>
                {costs.data.rows.map((row, index) => (
                  <tr key={`${row.bucket_start}-${row.tenant_id ?? "deployment"}-${index}`} className="border-t">
                    <Td>{formatTimestamp(row.bucket_start)}</Td>
                    <Td><IdValue value={row.tenant_id} /></Td>
                    <Td>{formatUsd(row.raw_cost_usd)}</Td>
                    <Td>{formatUsd(row.markup_usd)}</Td>
                    <Td>{formatUsd(row.tenant_price_usd)}</Td>
                    <Td>{formatUsd(row.idle_raw_cost_usd)}</Td>
                    <Td>{formatUsd(row.overhead_raw_cost_usd)}</Td>
                    <Td>
                      {row.estimated ? "Estimated " : ""}
                      {row.unpriced ? "Unpriced " : ""}
                      {row.settling ? "Incomplete" : ""}
                      {!row.estimated && !row.unpriced && !row.settling ? "—" : ""}
                    </Td>
                  </tr>
                ))}
              </tbody>
            </TableWrap>
          )}
        </Section>
      ) : null}

      {performance.ok && perf ? (
        <div className="grid gap-4 lg:grid-cols-2">
          <Section title="Queue delay" description="Combined queue wait series across replicas.">
            {perf.queue_delay.length === 0 ? (
              <EmptyState>No queue delay data in this range.</EmptyState>
            ) : (
              <TableWrap label="Queue delay">
                <TableHead>
                  <Th>Bucket</Th>
                  <Th>Queue</Th>
                  <Th>Work kind</Th>
                  <Th>Count</Th>
                  <Th>Avg</Th>
                  <Th>p95</Th>
                </TableHead>
                <tbody>
                  {perf.queue_delay.slice(0, 10).map((row, index) => (
                    <tr key={`${row.metric}-${row.queue ?? ""}-${index}`} className="border-t">
                      <Td>{formatTimestamp(row.bucket_start)}</Td>
                      <Td>{row.queue ?? "—"}</Td>
                      <Td>{row.work_kind ?? "—"}</Td>
                      <Td>{formatNumber(row.count, 0)}</Td>
                      <Td>{formatSeconds(row.average_seconds)}</Td>
                      <Td>{formatSeconds(row.p95_seconds)}</Td>
                    </tr>
                  ))}
                </tbody>
              </TableWrap>
            )}
          </Section>
          <Section title="Errors" description="API, job and model error counts in range.">
            {perf.errors.length === 0 ? (
              <EmptyState>No errors recorded in this range.</EmptyState>
            ) : (
              <TableWrap label="Errors">
                <TableHead>
                  <Th>Metric</Th>
                  <Th>Route / operation</Th>
                  <Th>Status</Th>
                  <Th>Count</Th>
                </TableHead>
                <tbody>
                  {perf.errors.slice(0, 10).map((row, index) => (
                    <tr key={`${row.metric}-${row.route ?? ""}-${index}`} className="border-t">
                      <Td>{row.metric}</Td>
                      <Td>{row.route ?? row.operation ?? "—"}</Td>
                      <Td>{row.status_code ?? row.error_type ?? "—"}</Td>
                      <Td>{formatNumber(row.count, 0)}</Td>
                    </tr>
                  ))}
                </tbody>
              </TableWrap>
            )}
          </Section>
        </div>
      ) : null}
    </div>
  );
}
