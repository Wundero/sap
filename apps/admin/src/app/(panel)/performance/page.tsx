import {
  formatNumber,
  formatSeconds,
  formatTimestamp,
  parsePerformanceFilters,
  performanceHref,
  type SearchParams,
} from "@/lib/reporting";
import { createPanelAdminClient } from "@/lib/server/admin-client";
import { requirePageSession } from "@/lib/server/page-session";
import { loadReport } from "@/lib/server/reporting";
import {
  EmptyState,
  FilterActions,
  FilterField,
  NativeSelect,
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
} from "@/components/report-ui";

export const dynamic = "force-dynamic";

export default async function PerformancePage({
  searchParams,
}: {
  searchParams: Promise<SearchParams>;
}) {
  const session = await requirePageSession();
  const params = await searchParams;
  const filters = parsePerformanceFilters(params);
  const client = createPanelAdminClient(session);
  const query = {
    from: filters.from || undefined,
    to: filters.to || undefined,
    step: filters.step || undefined,
  };
  const result = await loadReport(() => client.getAdminPerformance({ query }));
  const retryHref = performanceHref(filters);
  const clearHref = "/performance";

  return (
    <div className="space-y-6">
      <PageHeader
        title="Performance"
        description="Throughput, latency percentiles, queue delay and errors over time from durable Postgres minute summaries. Percentiles combine replicas before interpolation."
      >
        {result.ok ? <ReportIndicators indicators={result.data.indicators} /> : null}
      </PageHeader>

      <form method="get" action="/performance" className="grid gap-3 rounded-xl border p-3 sm:grid-cols-2 lg:grid-cols-4">
        <TextFilter
          id="performance-from"
          name="from"
          label="From (RFC 3339)"
          defaultValue={filters.from}
          placeholder="2026-05-01T00:00:00Z"
        />
        <TextFilter
          id="performance-to"
          name="to"
          label="To (RFC 3339)"
          defaultValue={filters.to}
          placeholder="2026-05-02T00:00:00Z"
        />
        <FilterField htmlFor="performance-step" label="Time step">
          <NativeSelect id="performance-step" name="step" defaultValue={filters.step}>
            <option value="">Aggregate range</option>
            <option value="hour">hour</option>
            <option value="day">day</option>
            <option value="month">month</option>
          </NativeSelect>
        </FilterField>
        <div className="flex items-end">
          <FilterActions clearHref={clearHref} />
        </div>
      </form>

      {result.ok ? (
        <>
          <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
            <StatCard
              label="Active sessions"
              value={formatNumber(result.data.capacity.active_leases, 0)}
              detail={`${result.data.capacity.active_workers} active workers · active work leases`}
            />
            <StatCard
              label="Queued work"
              value={formatNumber(
                result.data.capacity.queues.reduce((sum, queue) => sum + queue.pending, 0),
                0,
              )}
              detail={`${result.data.capacity.queues.reduce((sum, queue) => sum + queue.leased, 0)} leased`}
            />
            <StatCard
              label="Queue series"
              value={formatNumber(result.data.queue_delay.length, 0)}
              detail="Queue delay percentiles in range"
            />
            <StatCard
              label="Error count"
              value={formatNumber(
                result.data.errors.reduce((sum, row) => sum + row.count, 0),
                0,
              )}
              detail={`${result.data.errors.length} error series`}
            />
          </div>

          <Section title="Throughput" description="Request, job and audio throughput counters.">
            {result.data.throughput.length === 0 ? (
              <EmptyState>No throughput data in this range.</EmptyState>
            ) : (
              <TableWrap label="Throughput">
                <TableHead>
                  <Th>Bucket</Th>
                  <Th>Metric</Th>
                  <Th>Service</Th>
                  <Th>Role</Th>
                  <Th>Operation</Th>
                  <Th>Model</Th>
                  <Th>Queue</Th>
                  <Th>Work kind</Th>
                  <Th>Route</Th>
                  <Th>Count</Th>
                  <Th>Total</Th>
                  <Th>Average</Th>
                </TableHead>
                <tbody>
                  {result.data.throughput.map((row, index) => (
                    <tr key={`${row.metric}-${row.service_name}-${row.model ?? ""}-${index}`} className="border-t">
                      <Td>{formatTimestamp(row.bucket_start)}</Td>
                      <Td>{row.metric}</Td>
                      <Td>{row.service_name}</Td>
                      <Td>{row.service_role}</Td>
                      <Td>{row.operation ?? "—"}</Td>
                      <Td>{row.model ?? "—"}</Td>
                      <Td>{row.queue ?? "—"}</Td>
                      <Td>{row.work_kind ?? "—"}</Td>
                      <Td>{row.route ?? "—"}</Td>
                      <Td className="tabular-nums">{formatNumber(row.count, 0)}</Td>
                      <Td className="tabular-nums">{formatNumber(row.total, 4)}</Td>
                      <Td className="tabular-nums">
                        {row.average === null ? "—" : formatNumber(row.average, 4)}
                      </Td>
                    </tr>
                  ))}
                </tbody>
              </TableWrap>
            )}
          </Section>

          <Section
            title="Latency"
            description="Combined histogram percentiles across replicas; percentiles are bounded estimates."
          >
            {result.data.latency.length === 0 ? (
              <EmptyState>No latency data in this range.</EmptyState>
            ) : (
              <TableWrap label="Latency">
                <TableHead>
                  <Th>Bucket</Th>
                  <Th>Metric</Th>
                  <Th>Service</Th>
                  <Th>Role</Th>
                  <Th>Operation</Th>
                  <Th>Model</Th>
                  <Th>Route</Th>
                  <Th>Stage</Th>
                  <Th>Status</Th>
                  <Th>Count</Th>
                  <Th>Avg</Th>
                  <Th>p50</Th>
                  <Th>p90</Th>
                  <Th>p95</Th>
                  <Th>p99</Th>
                  <Th>Max</Th>
                </TableHead>
                <tbody>
                  {result.data.latency.map((row, index) => (
                    <tr key={`${row.metric}-${row.service_name}-${row.route ?? ""}-${index}`} className="border-t">
                      <Td>{formatTimestamp(row.bucket_start)}</Td>
                      <Td>{row.metric}</Td>
                      <Td>{row.service_name}</Td>
                      <Td>{row.service_role}</Td>
                      <Td>{row.operation ?? "—"}</Td>
                      <Td>{row.model ?? "—"}</Td>
                      <Td>{row.route ?? "—"}</Td>
                      <Td>{row.stage ?? "—"}</Td>
                      <Td>{row.status ?? "—"}</Td>
                      <Td className="tabular-nums">{formatNumber(row.count, 0)}</Td>
                      <Td className="tabular-nums">{formatSeconds(row.average_seconds)}</Td>
                      <Td className="tabular-nums">{formatSeconds(row.p50_seconds)}</Td>
                      <Td className="tabular-nums">{formatSeconds(row.p90_seconds)}</Td>
                      <Td className="tabular-nums">{formatSeconds(row.p95_seconds)}</Td>
                      <Td className="tabular-nums">{formatSeconds(row.p99_seconds)}</Td>
                      <Td className="tabular-nums">{formatSeconds(row.max_seconds)}</Td>
                    </tr>
                  ))}
                </tbody>
              </TableWrap>
            )}
          </Section>

          <Section title="Queues and errors" description="Queue delay, current queue depth and error series.">
            <div className="space-y-4">
              <div>
                <h3 className="mb-2 text-sm font-medium">Queue delay</h3>
                {result.data.queue_delay.length === 0 ? (
                  <EmptyState>No queue delay data in this range.</EmptyState>
                ) : (
                  <TableWrap label="Queue delay">
                    <TableHead>
                      <Th>Bucket</Th>
                      <Th>Metric</Th>
                      <Th>Queue</Th>
                      <Th>Work kind</Th>
                      <Th>Count</Th>
                      <Th>Avg</Th>
                      <Th>p50</Th>
                      <Th>p95</Th>
                      <Th>p99</Th>
                    </TableHead>
                    <tbody>
                      {result.data.queue_delay.map((row, index) => (
                        <tr key={`${row.metric}-${row.queue ?? ""}-${index}`} className="border-t">
                          <Td>{formatTimestamp(row.bucket_start)}</Td>
                          <Td>{row.metric}</Td>
                          <Td>{row.queue ?? "—"}</Td>
                          <Td>{row.work_kind ?? "—"}</Td>
                          <Td className="tabular-nums">{formatNumber(row.count, 0)}</Td>
                          <Td className="tabular-nums">{formatSeconds(row.average_seconds)}</Td>
                          <Td className="tabular-nums">{formatSeconds(row.p50_seconds)}</Td>
                          <Td className="tabular-nums">{formatSeconds(row.p95_seconds)}</Td>
                          <Td className="tabular-nums">{formatSeconds(row.p99_seconds)}</Td>
                        </tr>
                      ))}
                    </tbody>
                  </TableWrap>
                )}
              </div>
              <div>
                <h3 className="mb-2 text-sm font-medium">Current queue depth</h3>
                {result.data.capacity.queues.length === 0 ? (
                  <EmptyState>No queues reporting work.</EmptyState>
                ) : (
                  <TableWrap label="Current queue depth">
                    <TableHead>
                      <Th>Queue</Th>
                      <Th>Work kind</Th>
                      <Th>Pending</Th>
                      <Th>Leased</Th>
                      <Th>Oldest pending</Th>
                    </TableHead>
                    <tbody>
                      {result.data.capacity.queues.map((queue) => (
                        <tr key={`${queue.queue}-${queue.work_kind}`} className="border-t">
                          <Td>{queue.queue}</Td>
                          <Td>{queue.work_kind}</Td>
                          <Td className="tabular-nums">{formatNumber(queue.pending, 0)}</Td>
                          <Td className="tabular-nums">{formatNumber(queue.leased, 0)}</Td>
                          <Td className="tabular-nums">
                            {formatSeconds(queue.oldest_pending_seconds)}
                          </Td>
                        </tr>
                      ))}
                    </tbody>
                  </TableWrap>
                )}
              </div>
              <div>
                <h3 className="mb-2 text-sm font-medium">Errors</h3>
                {result.data.errors.length === 0 ? (
                  <EmptyState>No errors recorded in this range.</EmptyState>
                ) : (
                  <TableWrap label="Errors">
                    <TableHead>
                      <Th>Bucket</Th>
                      <Th>Metric</Th>
                      <Th>Service</Th>
                      <Th>Role</Th>
                      <Th>Route / operation</Th>
                      <Th>Queue</Th>
                      <Th>Work kind</Th>
                      <Th>Method</Th>
                      <Th>Status</Th>
                      <Th>Error type</Th>
                      <Th>Count</Th>
                    </TableHead>
                    <tbody>
                      {result.data.errors.map((row, index) => (
                        <tr key={`${row.metric}-${row.route ?? ""}-${index}`} className="border-t">
                          <Td>{formatTimestamp(row.bucket_start)}</Td>
                          <Td>{row.metric}</Td>
                          <Td>{row.service_name}</Td>
                          <Td>{row.service_role}</Td>
                          <Td>{row.route ?? row.operation ?? "—"}</Td>
                          <Td>{row.queue ?? "—"}</Td>
                          <Td>{row.work_kind ?? "—"}</Td>
                          <Td>{row.method ?? "—"}</Td>
                          <Td>{row.status_code ?? "—"}</Td>
                          <Td>{row.error_type ?? "—"}</Td>
                          <Td className="tabular-nums">{formatNumber(row.count, 0)}</Td>
                        </tr>
                      ))}
                    </tbody>
                  </TableWrap>
                )}
              </div>
            </div>
          </Section>
        </>
      ) : (
        <ReportError title="Could not load performance" message={result.error} retryHref={retryHref} />
      )}
    </div>
  );
}
