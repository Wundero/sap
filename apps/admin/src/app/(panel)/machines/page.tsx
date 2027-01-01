import {
  canAccessExport,
  csvHref,
  formatNumber,
  formatPercent,
  formatSeconds,
  formatUsd,
  machinesHref,
  parseMachineFilters,
  type SearchParams,
} from "@/lib/reporting";
import { createPanelAdminClient } from "@/lib/server/admin-client";
import { requirePageSession } from "@/lib/server/page-session";
import { loadReport } from "@/lib/server/reporting";
import {
  CsvExportLink,
  EmptyState,
  FilterActions,
  FlagBadges,
  IdValue,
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

export default async function MachinesPage({
  searchParams,
}: {
  searchParams: Promise<SearchParams>;
}) {
  const session = await requirePageSession();
  const params = await searchParams;
  const filters = parseMachineFilters(params);
  const client = createPanelAdminClient(session);
  const machineQuery = {
    from: filters.from || undefined,
    to: filters.to || undefined,
    machine: filters.machine || undefined,
    cursor: filters.cursor || undefined,
    limit: filters.limit,
  };
  const [machines, cluster] = await Promise.all([
    loadReport(() => client.listAdminMachineCosts({ query: machineQuery })),
    loadReport(() => client.getAdminClusterState()),
  ]);
  const canExport = canAccessExport(session.role, "machines");
  const retryHref = machinesHref(filters, filters.cursor);
  const clearHref = "/machines";

  return (
    <div className="space-y-6">
      <PageHeader
        title="Machines"
        description="Machine hardware, loaded models, use, idle time, idle cost and missing prices. Machine cost rows come from attributed and idle time rollups; hardware and loaded models come from cluster state."
      >
        {machines.ok ? (
          <>
            <ReportIndicators indicators={machines.data.indicators} />
            {canExport ? (
              <CsvExportLink href={csvHref("machines", filters)}>Export machines CSV</CsvExportLink>
            ) : null}
          </>
        ) : null}
      </PageHeader>

      <form method="get" action="/machines" className="grid gap-3 rounded-xl border p-3 sm:grid-cols-2 lg:grid-cols-4">
        <TextFilter
          id="machines-from"
          name="from"
          label="From (RFC 3339)"
          defaultValue={filters.from}
          placeholder="2026-03-01T00:00:00Z"
        />
        <TextFilter
          id="machines-to"
          name="to"
          label="To (RFC 3339)"
          defaultValue={filters.to}
          placeholder="2026-04-01T00:00:00Z"
        />
        <TextFilter
          id="machines-machine"
          name="machine"
          label="Machine ID"
          defaultValue={filters.machine}
          placeholder="machine id"
        />
        <div className="flex items-end">
          <FilterActions clearHref={clearHref} />
        </div>
      </form>

      {machines.ok ? (
        <>
          <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
            <StatCard
              label="Machine raw cost"
              value={formatUsd(machines.data.totals.raw_cost_usd)}
              detail={`${formatNumber(machines.data.totals.record_count, 0)} records`}
            />
            <StatCard
              label="Idle cost"
              value={formatUsd(machines.data.totals.idle_raw_cost_usd)}
              detail="Admin-only idle machine time"
            />
            <StatCard
              label="Attributed raw"
              value={formatUsd(machines.data.totals.attributed_raw_cost_usd)}
              detail="Work use"
            />
            <StatCard
              label="Missing prices"
              value={formatNumber(machines.data.totals.unpriced_records, 0)}
              detail={`${formatNumber(machines.data.totals.provisional_records, 0)} provisional records`}
            />
          </div>

          <Section
            title="Machine use and cost"
            description="Use reconciles attributed plus idle time to uptime. Rows with missing prices are marked."
          >
            {machines.data.rows.length === 0 ? (
              <EmptyState>No machine rows match these filters.</EmptyState>
            ) : (
              <TableWrap label="Machine use and cost">
                <TableHead>
                  <Th>Machine</Th>
                  <Th>Attributed</Th>
                  <Th>Idle</Th>
                  <Th>Uptime</Th>
                  <Th>Utilization</Th>
                  <Th>Raw cost</Th>
                  <Th>Idle cost</Th>
                  <Th>Attributed raw</Th>
                  <Th>Overhead raw</Th>
                  <Th>Records</Th>
                  <Th>Missing prices</Th>
                  <Th>Flags</Th>
                </TableHead>
                <tbody>
                  {machines.data.rows.map((row, index) => (
                    <tr key={`${row.machine}-${index}`} className="border-t">
                      <Td><code className="break-all text-[11px]">{row.machine}</code></Td>
                      <Td className="tabular-nums">{formatSeconds(row.attributed_seconds)}</Td>
                      <Td className="tabular-nums">{formatSeconds(row.idle_seconds)}</Td>
                      <Td className="tabular-nums">{formatSeconds(row.uptime_seconds)}</Td>
                      <Td className="tabular-nums">{formatPercent(row.utilization)}</Td>
                      <Td className="tabular-nums">{formatUsd(row.raw_cost_usd)}</Td>
                      <Td className="tabular-nums">{formatUsd(row.idle_raw_cost_usd)}</Td>
                      <Td className="tabular-nums">{formatUsd(row.attributed_raw_cost_usd)}</Td>
                      <Td className="tabular-nums">{formatUsd(row.overhead_raw_cost_usd)}</Td>
                      <Td className="tabular-nums">{formatNumber(row.record_count, 0)}</Td>
                      <Td>
                        {row.unpriced
                          ? `Missing price (${row.unpriced_records})`
                          : row.unpriced_records > 0
                            ? `${row.unpriced_records} unpriced`
                            : "None"}
                      </Td>
                      <Td>
                        <FlagBadges
                          estimated={row.estimated}
                          unpriced={row.unpriced}
                          settling={row.settling}
                        />
                      </Td>
                    </tr>
                  ))}
                </tbody>
              </TableWrap>
            )}
            <Pagination
              firstHref={machinesHref(filters)}
              nextHref={
                machines.data.next_cursor
                  ? machinesHref(filters, machines.data.next_cursor)
                  : null
              }
              hasCursor={Boolean(filters.cursor)}
            />
          </Section>
        </>
      ) : (
        <ReportError
          title="Could not load machine costs"
          message={machines.error}
          retryHref={retryHref}
        />
      )}

      <Section
        title="Hardware and loaded models"
        description="Cluster node hardware, loaded model versions and model placement metrics."
      >
        {!cluster.ok ? (
          <ReportError
            title="Could not load cluster state"
            message={cluster.error}
            retryHref={retryHref}
          />
        ) : !cluster.data.enabled ? (
          <EmptyState>Cluster state reporting is disabled for this deployment.</EmptyState>
        ) : (
          <div className="space-y-4">
            <p className="text-xs text-muted-foreground">
              Local node:{" "}
              {cluster.data.local_node ? (
                <IdValue value={cluster.data.local_node} />
              ) : (
                "not reported"
              )}
              {" · "}
              {cluster.data.nodes.length} node(s)
            </p>
            {cluster.data.nodes.length === 0 ? (
              <EmptyState>No cluster nodes have advertised state.</EmptyState>
            ) : (
              <TableWrap label="Cluster nodes">
                <TableHead>
                  <Th>Node ID</Th>
                  <Th>Health</Th>
                  <Th>Draining</Th>
                  <Th>CPU cores</Th>
                  <Th>Memory</Th>
                  <Th>GPUs</Th>
                  <Th>Loaded models</Th>
                  <Th>Active requests</Th>
                  <Th>Queued requests</Th>
                  <Th>Zone</Th>
                </TableHead>
                <tbody>
                  {cluster.data.nodes.map((node) => (
                    <tr key={node.node_id} className="border-t">
                      <Td><IdValue value={node.node_id} /></Td>
                      <Td>{node.healthy ? "Healthy" : "Unhealthy"}</Td>
                      <Td>{node.draining ? "Yes" : "No"}</Td>
                      <Td className="tabular-nums">{node.cpu_cores}</Td>
                      <Td className="tabular-nums">{node.memory_mb} MB</Td>
                      <Td>
                        {node.gpus.length === 0
                          ? "None"
                          : node.gpus
                              .map((gpu) => `${gpu.name} (${gpu.memory_mb} MB)`)
                              .join(", ")}
                      </Td>
                      <Td>
                        {node.loaded_models.length === 0
                          ? "None"
                          : node.loaded_models
                              .map((model) => `${model.model_id}@${model.model_version}`)
                              .join(", ")}
                      </Td>
                      <Td className="tabular-nums">{node.active_requests}</Td>
                      <Td className="tabular-nums">{node.queued_requests}</Td>
                      <Td>{node.zone ?? "—"}</Td>
                    </tr>
                  ))}
                </tbody>
              </TableWrap>
            )}
            <div>
              <h3 className="mb-2 text-sm font-medium">Model placement</h3>
              {cluster.data.models.length === 0 ? (
                <EmptyState>No model placement metrics reported.</EmptyState>
              ) : (
                <TableWrap label="Model placement">
                  <TableHead>
                    <Th>Model</Th>
                    <Th>Version</Th>
                    <Th>Copies</Th>
                    <Th>Loaded copies</Th>
                    <Th>Free slots</Th>
                    <Th>Moves</Th>
                    <Th>Refused work</Th>
                  </TableHead>
                  <tbody>
                    {cluster.data.models.map((model) => (
                      <tr key={`${model.model_id}-${model.model_version}`} className="border-t">
                        <Td>{model.model_id}</Td>
                        <Td>{model.model_version}</Td>
                        <Td className="tabular-nums">{model.copies}</Td>
                        <Td className="tabular-nums">{model.loaded_copies}</Td>
                        <Td>
                          {model.free_slots.length === 0
                            ? "—"
                            : model.free_slots.map((slot) => `${slot.kind}:${slot.free}`).join(", ")}
                        </Td>
                        <Td className="tabular-nums">{model.moves}</Td>
                        <Td className="tabular-nums">{model.refused_work}</Td>
                      </tr>
                    ))}
                  </tbody>
                </TableWrap>
              )}
            </div>
            {cluster.data.unplaced_models.length > 0 ? (
              <p className="text-xs text-muted-foreground">
                Unplaced models:{" "}
                {cluster.data.unplaced_models
                  .map((model) => `${model.model_id}@${model.model_version}`)
                  .join(", ")}
              </p>
            ) : null}
          </div>
        )}
      </Section>
    </div>
  );
}
