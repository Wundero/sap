import {
  REPORT_STEPS,
  canAccessExport,
  csvHref,
  formatNumber,
  formatTimestamp,
  formatUsd,
  overheadHref,
  parseOverheadFilters,
  type SearchParams,
} from "@/lib/reporting";
import { createPanelAdminClient } from "@/lib/server/admin-client";
import { requirePageSession } from "@/lib/server/page-session";
import { loadReport } from "@/lib/server/reporting";
import {
  CsvExportLink,
  EmptyState,
  FilterActions,
  FilterField,
  FlagBadges,
  IdValue,
  NativeSelect,
  PageHeader,
  Pagination,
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

export default async function OverheadPage({
  searchParams,
}: {
  searchParams: Promise<SearchParams>;
}) {
  const session = await requirePageSession();
  const params = await searchParams;
  const filters = parseOverheadFilters(params);
  const client = createPanelAdminClient(session);
  const overheadQuery = {
    from: filters.from || undefined,
    to: filters.to || undefined,
    tenant_id: filters.tenantId || undefined,
    cursor: filters.cursor || undefined,
    limit: filters.limit,
  };
  const trendQuery = {
    from: filters.from || undefined,
    to: filters.to || undefined,
    tenant_id: filters.tenantId || undefined,
    group_by: ["cause", "billing_class"],
    step: filters.step,
    limit: 500,
  };
  const [overhead, trend] = await Promise.all([
    loadReport(() => client.listAdminOverheadCosts({ query: overheadQuery })),
    loadReport(() => client.listAdminCosts({ query: trendQuery })),
  ]);
  const canExport = canAccessExport(session.role, "overhead");
  const retryHref = overheadHref(filters, filters.cursor);
  const clearHref = "/overhead";
  const trendRows = trend.ok
    ? trend.data.rows.filter(
        (row) => row.billing_class === "overhead" || row.billing_class === "idle",
      )
    : [];
  const trendTruncated = trend.ok && trend.data.next_cursor !== null;

  return (
    <div className="space-y-6">
      <PageHeader
        title="Overhead"
        description="What the deployment pays for beyond billable tenant work: failed attempts, shadow models, re-embedding, evaluation, email, shared services and idle time. Idle and overhead are admin-only and never billed to tenants."
      >
        {overhead.ok ? (
          <>
            <ReportIndicators indicators={overhead.data.indicators} />
            {canExport ? (
              <CsvExportLink href={csvHref("overhead", filters)}>Export overhead CSV</CsvExportLink>
            ) : null}
          </>
        ) : null}
      </PageHeader>

      <form method="get" action="/overhead" className="grid gap-3 rounded-xl border p-3 sm:grid-cols-2 lg:grid-cols-5">
        <TextFilter
          id="overhead-from"
          name="from"
          label="From (RFC 3339)"
          defaultValue={filters.from}
          placeholder="2026-03-01T00:00:00Z"
        />
        <TextFilter
          id="overhead-to"
          name="to"
          label="To (RFC 3339)"
          defaultValue={filters.to}
          placeholder="2026-04-01T00:00:00Z"
        />
        <TextFilter
          id="overhead-tenant"
          name="tenant_id"
          label="Tenant ID"
          defaultValue={filters.tenantId}
          placeholder="UUID"
        />
        <FilterField htmlFor="overhead-step" label="Trend step">
          <NativeSelect id="overhead-step" name="step" defaultValue={filters.step}>
            {REPORT_STEPS.map((step) => (
              <option key={step} value={step}>
                {step}
              </option>
            ))}
          </NativeSelect>
        </FilterField>
        <div className="flex items-end">
          <FilterActions clearHref={clearHref} />
        </div>
      </form>

      {overhead.ok ? (
        <>
          <div className="grid gap-3 sm:grid-cols-3">
            <StatCard
              label="Overhead + idle"
              value={formatUsd(overhead.data.totals.raw_cost_usd)}
              detail={`${formatNumber(overhead.data.totals.record_count, 0)} records`}
            />
            <StatCard
              label="Overhead (excluding idle)"
              value={formatUsd(overhead.data.totals.overhead_raw_cost_usd)}
              detail="Admin-only"
            />
            <StatCard
              label="Idle time"
              value={formatUsd(overhead.data.totals.idle_raw_cost_usd)}
              detail="Admin-only"
            />
          </div>

          <Section
            title="By cause and tenant"
            description="Deployment-wide rows such as idle and shared services have no tenant ID. Tenant filters exclude deployment-wide rows."
          >
            {overhead.data.rows.length === 0 ? (
              <EmptyState>No overhead rows match these filters.</EmptyState>
            ) : (
              <TableWrap label="Overhead by cause">
                <TableHead>
                  <Th>Cause</Th>
                  <Th>Tenant ID</Th>
                  <Th>Raw cost</Th>
                  <Th>Markup</Th>
                  <Th>Tenant price</Th>
                  <Th>Records</Th>
                  <Th>Flags</Th>
                </TableHead>
                <tbody>
                  {overhead.data.rows.map((row, index) => (
                    <tr key={`${row.cause}-${row.tenant_id ?? "deployment"}-${index}`} className="border-t">
                      <Td>{row.cause}</Td>
                      <Td>
                        {row.tenant_id ? (
                          <IdValue value={row.tenant_id} />
                        ) : (
                          <span className="text-muted-foreground">Deployment-wide</span>
                        )}
                      </Td>
                      <Td className="tabular-nums">{formatUsd(row.raw_cost_usd)}</Td>
                      <Td className="tabular-nums">{formatUsd(row.markup_usd)}</Td>
                      <Td className="tabular-nums">{formatUsd(row.tenant_price_usd)}</Td>
                      <Td className="tabular-nums">{formatNumber(row.record_count, 0)}</Td>
                      <Td>
                        <FlagBadges
                          estimated={row.estimated}
                          unpriced={row.unpriced}
                          settling={row.settling}
                          missingPrices={`Missing price (${row.unpriced_records})`}
                        />
                      </Td>
                    </tr>
                  ))}
                </tbody>
              </TableWrap>
            )}
            <Pagination
              firstHref={overheadHref(filters)}
              nextHref={
                overhead.data.next_cursor
                  ? overheadHref(filters, overhead.data.next_cursor)
                  : null
              }
              hasCursor={Boolean(filters.cursor)}
            />
          </Section>
        </>
      ) : (
        <ReportError title="Could not load overhead" message={overhead.error} retryHref={retryHref} />
      )}

      <Section
        title="Overhead trend"
        description={`Idle and overhead raw cost per ${filters.step} bucket by cause.${
          trendTruncated ? " Showing the first 500 rows; narrow the date range for a complete trend." : ""
        }`}
      >
        {!trend.ok ? (
          <ReportError
            title="Could not load overhead trend"
            message={trend.error}
            retryHref={retryHref}
          />
        ) : trendRows.length === 0 ? (
          <EmptyState>No overhead or idle trend rows match these filters.</EmptyState>
        ) : (
          <TableWrap label="Overhead trend">
            <TableHead>
              <Th>Bucket</Th>
              <Th>Cause</Th>
              <Th>Raw cost</Th>
              <Th>Records</Th>
              <Th>Flags</Th>
            </TableHead>
            <tbody>
              {trendRows.map((row, index) => (
                <tr key={`${row.bucket_start}-${row.overhead_cause ?? row.billing_class}-${index}`} className="border-t">
                  <Td>{formatTimestamp(row.bucket_start)}</Td>
                  <Td>
                    {row.overhead_cause ?? (row.billing_class === "idle" ? "idle" : "other")}
                  </Td>
                  <Td className="tabular-nums">{formatUsd(row.raw_cost_usd)}</Td>
                  <Td className="tabular-nums">{formatNumber(row.record_count, 0)}</Td>
                  <Td>
                    <FlagBadges
                      estimated={row.estimated}
                      unpriced={row.unpriced}
                      settling={row.settling}
                      missingPrices={`Missing price (${row.unpriced_records})`}
                    />
                  </Td>
                </tr>
              ))}
            </tbody>
          </TableWrap>
        )}
      </Section>
    </div>
  );
}
