import Link from "next/link";
import {
  REPORT_GROUPS,
  REPORT_STEPS,
  canAccessExport,
  csvHref,
  formatNumber,
  formatTimestamp,
  formatUsd,
  parseUsageCostFilters,
  readParam,
  usageCostHref,
  type ReportGroup,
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

const GROUP_LABELS: Record<ReportGroup, string> = {
  tenant: "Tenant ID",
  app: "App ID",
  user: "Internal user ID",
  recording: "Recording ID",
  model: "Model",
  machine: "Machine",
  resource_type: "Resource type",
};

export default async function UsagePage({
  searchParams,
}: {
  searchParams: Promise<SearchParams>;
}) {
  const session = await requirePageSession();
  const params = await searchParams;
  const view = readParam(params, "view") === "usage" ? "usage" : "costs";
  const cursor = readParam(params, "cursor");
  const filters = parseUsageCostFilters(params);
  const client = createPanelAdminClient(session);
  const query = {
    from: filters.from || undefined,
    to: filters.to || undefined,
    tenant_id: filters.tenantId || undefined,
    app_id: filters.appId || undefined,
    user_id: filters.userId || undefined,
    recording_id: filters.recordingId || undefined,
    model: filters.model || undefined,
    machine: filters.machine || undefined,
    resource_type: filters.resourceType || undefined,
    group_by: filters.groups.length > 0 ? [...filters.groups] : undefined,
    step: filters.step,
    limit: filters.limit,
    cursor: cursor || undefined,
  };

  const usageResult =
    view === "usage"
      ? await loadReport(() => client.listAdminUsage({ query }))
      : null;
  const costResult =
    view === "costs"
      ? await loadReport(() => client.listAdminCosts({ query }))
      : null;
  const retryHref = usageCostHref(view, filters, cursor);
  const canExport = canAccessExport(session.role, view);
  const exportLink = csvHref(view, filters);
  const clearHref = `/usage?view=${view}`;

  return (
    <div className="space-y-6">
      <PageHeader
        title="Usage and costs"
        description="Filter and group usage or cost records by tenant, app, internal user ID, recording, model, machine and resource. Filters stay in the URL so views can be shared. Only internal IDs are shown."
      />

      <nav aria-label="Report view" className="flex flex-wrap gap-1">
        {(
          [
            ["costs", "Costs"],
            ["usage", "Usage"],
          ] as const
        ).map(([value, label]) => (
          <Link
            key={value}
            href={usageCostHref(value, filters)}
            aria-current={view === value ? "page" : undefined}
            className={
              view === value
                ? "rounded-md bg-primary px-3 py-1.5 text-sm font-medium text-primary-foreground"
                : "rounded-md border px-3 py-1.5 text-sm font-medium hover:bg-muted focus-visible:ring-3 focus-visible:ring-ring/50 focus-visible:outline-none"
            }
          >
            {label}
          </Link>
        ))}
      </nav>

      <form method="get" action="/usage" className="space-y-4 rounded-xl border p-3">
        <input type="hidden" name="view" value={view} />
        <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
          <TextFilter
            id="usage-from"
            name="from"
            label="From (RFC 3339)"
            defaultValue={filters.from}
            placeholder="2026-03-01T00:00:00Z"
          />
          <TextFilter
            id="usage-to"
            name="to"
            label="To (RFC 3339)"
            defaultValue={filters.to}
            placeholder="2026-04-01T00:00:00Z"
          />
          <FilterField htmlFor="usage-step" label="Time step">
            <NativeSelect id="usage-step" name="step" defaultValue={filters.step}>
              {REPORT_STEPS.map((step) => (
                <option key={step} value={step}>
                  {step}
                </option>
              ))}
            </NativeSelect>
          </FilterField>
          <TextFilter
            id="usage-limit"
            name="limit"
            type="number"
            label="Rows per page"
            defaultValue={String(filters.limit)}
          />
          <TextFilter
            id="usage-tenant"
            name="tenant_id"
            label="Tenant ID"
            defaultValue={filters.tenantId}
            placeholder="UUID"
          />
          <TextFilter
            id="usage-app"
            name="app_id"
            label="App ID"
            defaultValue={filters.appId}
            placeholder="UUID"
          />
          <TextFilter
            id="usage-user"
            name="user_id"
            label="Internal user ID"
            defaultValue={filters.userId}
            placeholder="UUID"
          />
          <TextFilter
            id="usage-recording"
            name="recording_id"
            label="Recording ID"
            defaultValue={filters.recordingId}
            placeholder="UUID"
          />
          <TextFilter
            id="usage-model"
            name="model"
            label="Model"
            defaultValue={filters.model}
            placeholder="model id"
          />
          <TextFilter
            id="usage-machine"
            name="machine"
            label="Machine"
            defaultValue={filters.machine}
            placeholder="machine id"
          />
          <TextFilter
            id="usage-resource"
            name="resource_type"
            label="Resource type"
            defaultValue={filters.resourceType}
            placeholder="gpu_seconds, byte_hours, gpu..."
          />
        </div>
        <fieldset className="space-y-2">
          <legend className="text-xs font-medium">Group by</legend>
          <div className="flex flex-wrap gap-x-4 gap-y-2">
            {REPORT_GROUPS.map((group) => (
              <label key={group} className="flex items-center gap-2 text-xs">
                <input
                  type="checkbox"
                  name="group_by"
                  value={group}
                  defaultChecked={filters.groups.includes(group)}
                  className="size-4 rounded border-input accent-primary focus-visible:ring-3 focus-visible:ring-ring/50 focus-visible:outline-none"
                />
                {GROUP_LABELS[group]}
              </label>
            ))}
          </div>
          <p className="text-xs text-muted-foreground">
            Time buckets are always included. Grouping keys are ordered canonically by the admin API.
          </p>
        </fieldset>
        <FilterActions clearHref={clearHref} />
      </form>

      {usageResult ? (
        usageResult.ok ? (
          <Section
            title="Usage"
            description="Net quantities with estimated portions marked. No user references, app names or content."
            actions={
              <>
                <ReportIndicators indicators={usageResult.data.indicators} />
                {canExport ? <CsvExportLink href={exportLink}>Export usage CSV</CsvExportLink> : null}
              </>
            }
          >
            {usageResult.data.rows.length === 0 ? (
              <EmptyState>No usage rows match these filters.</EmptyState>
            ) : (
              <TableWrap label="Usage report">
                <TableHead>
                  <Th>Bucket</Th>
                  <Th>Tenant ID</Th>
                  <Th>App ID</Th>
                  <Th>User ID</Th>
                  <Th>Recording ID</Th>
                  <Th>Model</Th>
                  <Th>Machine</Th>
                  <Th>Resource type</Th>
                  <Th>Operation</Th>
                  <Th>Dimension</Th>
                  <Th>Billable</Th>
                  <Th>Overhead cause</Th>
                  <Th>Amount</Th>
                  <Th>Estimated portion</Th>
                  <Th>Records</Th>
                  <Th>Flags</Th>
                </TableHead>
                <tbody>
                  {usageResult.data.rows.map((row, index) => (
                    <tr key={`${row.bucket_start}-${row.operation}-${index}`} className="border-t">
                      <Td>{formatTimestamp(row.bucket_start)}</Td>
                      <Td><IdValue value={row.tenant_id} /></Td>
                      <Td><IdValue value={row.app_id} /></Td>
                      <Td><IdValue value={row.user_id} /></Td>
                      <Td><IdValue value={row.recording_id} /></Td>
                      <Td>{row.model ?? "—"}</Td>
                      <Td>{row.machine ?? "—"}</Td>
                      <Td>{row.resource_type ?? "—"}</Td>
                      <Td>{row.operation}</Td>
                      <Td>{row.dimension}</Td>
                      <Td>{row.billable ? "Billable" : "Not billable"}</Td>
                      <Td>{row.overhead_cause ?? "—"}</Td>
                      <Td className="tabular-nums">{formatNumber(row.amount, 4)}</Td>
                      <Td className="tabular-nums">{formatNumber(row.estimated_amount, 4)}</Td>
                      <Td className="tabular-nums">{formatNumber(row.record_count, 0)}</Td>
                      <Td>
                        <FlagBadges estimated={row.estimated} />
                      </Td>
                    </tr>
                  ))}
                </tbody>
              </TableWrap>
            )}
            <Pagination
              firstHref={usageCostHref("usage", filters)}
              nextHref={
                usageResult.data.next_cursor
                  ? usageCostHref("usage", filters, usageResult.data.next_cursor)
                  : null
              }
              hasCursor={Boolean(cursor)}
            />
          </Section>
        ) : (
          <ReportError
            title="Could not load usage"
            message={usageResult.error}
            retryHref={retryHref}
          />
        )
      ) : null}

      {costResult ? (
        costResult.ok ? (
          <>
            <div className="flex flex-wrap items-center justify-between gap-2">
              <ReportIndicators indicators={costResult.data.indicators} />
              {canExport ? <CsvExportLink href={exportLink}>Export cost CSV</CsvExportLink> : null}
            </div>
            <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
              <StatCard
                label="Raw cost"
                value={formatUsd(costResult.data.totals.raw_cost_usd)}
                detail={`${formatNumber(costResult.data.totals.record_count, 0)} records`}
              />
              <StatCard
                label="Markup"
                value={formatUsd(costResult.data.totals.markup_usd)}
                detail="Tenant markup"
              />
              <StatCard
                label="Tenant price"
                value={formatUsd(costResult.data.totals.tenant_price_usd)}
                detail="Raw + markup"
              />
              <StatCard
                label="Attributed raw"
                value={formatUsd(costResult.data.totals.attributed_raw_cost_usd)}
                detail="Billable work"
              />
              <StatCard
                label="Overhead raw"
                value={formatUsd(costResult.data.totals.overhead_raw_cost_usd)}
                detail="Admin-only overhead"
              />
              <StatCard
                label="Idle raw"
                value={formatUsd(costResult.data.totals.idle_raw_cost_usd)}
                detail="Admin-only idle time"
              />
            </div>
            <Section
              title="Costs"
              description="Exact-decimal USD split into raw cost, markup and tenant price. Idle and overhead are admin-only."
            >
              {costResult.data.rows.length === 0 ? (
                <EmptyState>No cost rows match these filters.</EmptyState>
              ) : (
                <TableWrap label="Cost report">
                  <TableHead>
                    <Th>Bucket</Th>
                    <Th>Tenant ID</Th>
                    <Th>App ID</Th>
                    <Th>User ID</Th>
                    <Th>Recording ID</Th>
                    <Th>Model</Th>
                    <Th>Machine</Th>
                    <Th>Resource type</Th>
                    <Th>Category</Th>
                    <Th>Billing class</Th>
                    <Th>Overhead cause</Th>
                    <Th>Operation</Th>
                    <Th>Dimension</Th>
                    <Th>Raw</Th>
                    <Th>Markup</Th>
                    <Th>Tenant price</Th>
                    <Th>Attributed</Th>
                    <Th>Overhead</Th>
                    <Th>Idle</Th>
                    <Th>Records</Th>
                    <Th>Flags</Th>
                  </TableHead>
                  <tbody>
                    {costResult.data.rows.map((row, index) => (
                      <tr key={`${row.bucket_start}-${row.operation ?? ""}-${index}`} className="border-t">
                        <Td>{formatTimestamp(row.bucket_start)}</Td>
                        <Td><IdValue value={row.tenant_id} /></Td>
                        <Td><IdValue value={row.app_id} /></Td>
                        <Td><IdValue value={row.user_id} /></Td>
                        <Td><IdValue value={row.recording_id} /></Td>
                        <Td>{row.model ?? "—"}</Td>
                        <Td>{row.machine ?? "—"}</Td>
                        <Td>{row.resource_type ?? "—"}</Td>
                        <Td>{row.category ?? "—"}</Td>
                        <Td>{row.billing_class ?? "—"}</Td>
                        <Td>{row.overhead_cause ?? "—"}</Td>
                        <Td>{row.operation ?? "—"}</Td>
                        <Td>{row.dimension ?? "—"}</Td>
                        <Td className="tabular-nums">{formatUsd(row.raw_cost_usd)}</Td>
                        <Td className="tabular-nums">{formatUsd(row.markup_usd)}</Td>
                        <Td className="tabular-nums">{formatUsd(row.tenant_price_usd)}</Td>
                        <Td className="tabular-nums">{formatUsd(row.attributed_raw_cost_usd)}</Td>
                        <Td className="tabular-nums">{formatUsd(row.overhead_raw_cost_usd)}</Td>
                        <Td className="tabular-nums">{formatUsd(row.idle_raw_cost_usd)}</Td>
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
                firstHref={usageCostHref("costs", filters)}
                nextHref={
                  costResult.data.next_cursor
                    ? usageCostHref("costs", filters, costResult.data.next_cursor)
                    : null
                }
                hasCursor={Boolean(cursor)}
              />
            </Section>
          </>
        ) : (
          <ReportError
            title="Could not load costs"
            message={costResult.error}
            retryHref={retryHref}
          />
        )
      ) : null}
    </div>
  );
}
