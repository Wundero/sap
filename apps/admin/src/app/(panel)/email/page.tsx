import { Alert, AlertDescription, AlertTitle, Badge } from "@sam-audio/ui";
import {
  canWriteSettings,
  emailHref,
  parseEmailFilters,
  sumDecimalStrings,
} from "@/lib/operations";
import { formatNumber, formatUsd, readParam, type SearchParams } from "@/lib/reporting";
import { createPanelAdminClient } from "@/lib/server/admin-client";
import { requirePageSession } from "@/lib/server/page-session";
import { loadReport } from "@/lib/server/reporting";
import { clearEmailSuppressionAction } from "@/lib/server/actions/operations";
import { MutationForm } from "@/components/mutation-form";
import { PageNotice } from "@/components/operation-ui";
import {
  EmptyState,
  FilterActions,
  IdValue,
  PageHeader,
  ReportError,
  Section,
  StatCard,
  TableHead,
  TableWrap,
  Td,
  TextFilter,
  Th,
} from "@/components/report-ui";

export const dynamic = "force-dynamic";

export default async function EmailPage({
  searchParams,
}: {
  searchParams: Promise<SearchParams>;
}) {
  const session = await requirePageSession();
  const params = await searchParams;
  const filters = parseEmailFilters(params);
  const notice = readParam(params, "notice");
  const error = readParam(params, "error");
  const href = emailHref(filters);
  const canClear = canWriteSettings(session.role);
  const client = createPanelAdminClient(session);
  const [stats, suppressions] = await Promise.all([
    loadReport(() =>
      client.getAdminEmailStats({
        query: {
          tenant_id: filters.tenantId || undefined,
          message_type: filters.messageType || undefined,
          after: filters.after || undefined,
          before: filters.before || undefined,
        },
      }),
    ),
    loadReport(() => client.listAdminEmailSuppressions()),
  ]);
  const rows = stats.ok ? stats.data.rows : [];
  const activeSuppressions = suppressions.ok
    ? suppressions.data.suppressions.filter((entry) => !entry.cleared_at)
    : [];
  const totals = {
    total: rows.reduce((sum, row) => sum + row.total, 0),
    pending: rows.reduce((sum, row) => sum + row.pending, 0),
    sent: rows.reduce((sum, row) => sum + row.sent, 0),
    failed: rows.reduce((sum, row) => sum + row.failed, 0),
    blocked: rows.reduce((sum, row) => sum + row.blocked, 0),
    attempts: rows.reduce((sum, row) => sum + row.attempts, 0),
    bounced: rows.reduce((sum, row) => sum + row.bounced, 0),
    complained: rows.reduce((sum, row) => sum + row.complained, 0),
    cost: sumDecimalStrings(rows.map((row) => row.cost_usd)),
  };

  return (
    <div className="space-y-6">
      <PageHeader
        title="Email"
        description="Outbox delivery status, failures, blocked/suppression counts and admin-only email cost by message type and tenant ID. Addresses and message content are never shown."
      />
      <PageNotice notice={notice} error={error} />

      {stats.ok && !stats.data.configured ? (
        <Alert>
          <AlertTitle>Email is not configured</AlertTitle>
          <AlertDescription>
            Email is off until a backend (SES v2 or SMTP) is configured. Outbox
            counts remain visible for any historical records.
          </AlertDescription>
        </Alert>
      ) : null}

      <form
        method="get"
        action="/email"
        className="grid gap-3 rounded-xl border p-3 sm:grid-cols-2 lg:grid-cols-5"
      >
        <TextFilter
          id="email-tenant"
          name="tenant_id"
          label="Tenant ID"
          defaultValue={filters.tenantId}
          placeholder="UUID"
        />
        <TextFilter
          id="email-type"
          name="message_type"
          label="Message type"
          defaultValue={filters.messageType}
          placeholder="verification"
        />
        <TextFilter
          id="email-after"
          name="after"
          label="After (RFC 3339)"
          defaultValue={filters.after}
          placeholder="2026-03-01T00:00:00Z"
        />
        <TextFilter
          id="email-before"
          name="before"
          label="Before (RFC 3339)"
          defaultValue={filters.before}
          placeholder="2026-04-01T00:00:00Z"
        />
        <div className="flex items-end">
          <FilterActions clearHref="/email" />
        </div>
      </form>

      {!stats.ok ? (
        <ReportError
          title="Could not load email delivery stats"
          message={stats.error}
          retryHref={href}
        />
      ) : (
        <>
          <div className="flex flex-wrap items-center gap-2 text-xs">
            <Badge variant={stats.data.configured ? "secondary" : "destructive"}>
              {stats.data.configured ? "Configured" : "Not configured"}
            </Badge>
            {stats.data.backend ? (
              <Badge variant="outline">Backend: {stats.data.backend}</Badge>
            ) : null}
            <span className="text-muted-foreground">
              Cost is admin-only overhead from the cost engine; it is never
              billed to tenants. Blocked counts include active suppressions.
            </span>
          </div>
          <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
            <StatCard
              label="Outbox total"
              value={formatNumber(totals.total, 0)}
              detail={`${formatNumber(totals.attempts, 0)} delivery attempts`}
            />
            <StatCard
              label="Pending / sent"
              value={`${formatNumber(totals.pending, 0)} / ${formatNumber(totals.sent, 0)}`}
              detail={`${formatNumber(totals.failed, 0)} failed · ${formatNumber(totals.blocked, 0)} blocked`}
            />
            <StatCard
              label="Bounced / complained"
              value={`${formatNumber(totals.bounced, 0)} / ${formatNumber(totals.complained, 0)}`}
              detail="Provider events; addresses are stored only as hashes"
            />
            <StatCard
              label="Email cost"
              value={formatUsd(totals.cost)}
              detail="Admin-only overhead"
            />
          </div>
          <Section
            title="Delivery by message type and tenant"
            description="Only counts and cost are shown. No recipient address, subject, body or message content is rendered."
          >
            {stats.data.rows.length === 0 ? (
              <EmptyState>No email rows match these filters.</EmptyState>
            ) : (
              <TableWrap label="Email delivery statistics">
                <TableHead>
                  <Th>Message type</Th>
                  <Th>Tenant ID</Th>
                  <Th>Total</Th>
                  <Th>Pending</Th>
                  <Th>Sent</Th>
                  <Th>Failed</Th>
                  <Th>Blocked</Th>
                  <Th>Attempts</Th>
                  <Th>Bounced</Th>
                  <Th>Complained</Th>
                  <Th>Cost (admin)</Th>
                </TableHead>
                <tbody>
                  {stats.data.rows.map((row, index) => (
                    <tr
                      key={`${row.message_type}-${row.tenant_id ?? "deployment"}-${index}`}
                      className="border-t align-top"
                    >
                      <Td>{row.message_type}</Td>
                      <Td>
                        {row.tenant_id ? (
                          <IdValue value={row.tenant_id} />
                        ) : (
                          <span className="text-muted-foreground">
                            Deployment-wide
                          </span>
                        )}
                      </Td>
                      <Td className="tabular-nums">{formatNumber(row.total, 0)}</Td>
                      <Td className="tabular-nums">{formatNumber(row.pending, 0)}</Td>
                      <Td className="tabular-nums">{formatNumber(row.sent, 0)}</Td>
                      <Td className="tabular-nums">{formatNumber(row.failed, 0)}</Td>
                      <Td className="tabular-nums">{formatNumber(row.blocked, 0)}</Td>
                      <Td className="tabular-nums">{formatNumber(row.attempts, 0)}</Td>
                      <Td className="tabular-nums">{formatNumber(row.bounced, 0)}</Td>
                      <Td className="tabular-nums">{formatNumber(row.complained, 0)}</Td>
                      <Td className="tabular-nums">{formatUsd(row.cost_usd)}</Td>
                    </tr>
                  ))}
                </tbody>
              </TableWrap>
            )}
          </Section>
        </>
      )}

      <Section
        title="Blocked / suppression hashes"
        description="Bounced and complaining recipients are stored only as keyed hashes. Clearing a suppression allows future enqueues to that hash."
      >
        {!suppressions.ok ? (
          <ReportError
            title="Could not load email suppressions"
            message={suppressions.error}
            retryHref={href}
          />
        ) : suppressions.data.suppressions.length === 0 ? (
          <EmptyState>No email suppressions.</EmptyState>
        ) : (
          <>
            <div className="flex flex-wrap items-center gap-2 text-xs">
              <Badge variant={activeSuppressions.length > 0 ? "destructive" : "outline"}>
                {formatNumber(activeSuppressions.length, 0)} active suppressions
              </Badge>
            </div>
            <TableWrap label="Email suppressions">
              <TableHead>
                <Th>Address hash</Th>
                <Th>Reason</Th>
                <Th>Provider message ID</Th>
                <Th>Created</Th>
                <Th>Updated</Th>
                <Th>Cleared</Th>
                {canClear ? <Th>Actions</Th> : null}
              </TableHead>
              <tbody>
                {suppressions.data.suppressions.map((entry) => (
                  <tr key={entry.address_hash} className="border-t align-top">
                    <Td>
                      <IdValue value={entry.address_hash} />
                    </Td>
                    <Td>{entry.reason}</Td>
                    <Td>
                      <IdValue value={entry.provider_message_id} />
                    </Td>
                    <Td>{entry.created_at}</Td>
                    <Td>{entry.updated_at}</Td>
                    <Td>{entry.cleared_at ?? "—"}</Td>
                    {canClear ? (
                      <Td>
                        {!entry.cleared_at ? (
                          <MutationForm
                            action={clearEmailSuppressionAction}
                            submitLabel="Clear suppression"
                            danger
                            confirmEffect="Clears this bounce/complaint suppression. Future email to the matching address hash will be allowed again."
                            hidden={{
                              address_hash: entry.address_hash,
                              return_to: href,
                            }}
                          />
                        ) : (
                          <span className="text-muted-foreground">—</span>
                        )}
                      </Td>
                    ) : null}
                  </tr>
                ))}
              </tbody>
            </TableWrap>
          </>
        )}
      </Section>
    </div>
  );
}
