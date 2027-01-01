import Link from "next/link";
import { notFound, redirect } from "next/navigation";
import type {
  CostReport,
  LimitsView,
  UsageReport,
} from "@sam-audio/server-sdk";
import { SapApiError } from "@sam-audio/server-sdk";
import {
  Alert,
  AlertDescription,
  AlertTitle,
  Badge,
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  Input,
  Label,
  Separator,
} from "@sam-audio/ui";
import { FormPanel } from "@/components/form-panel";
import { TeamNav } from "@/components/team-nav";
import { REPORT_GROUPS, REPORT_STEPS } from "@/lib/constants";
import { formatDateTime, formatUsd } from "@/lib/format";
import { getDb } from "@/lib/server/db";
import { panelErrorMessage, requireTeamSap } from "@/lib/server/panel-api";
import {
  parseReportQuery,
  reportSearchParams,
} from "@/lib/server/reporting";
import { getSessionUser } from "@/lib/server/session";
import { canManageBilling, getTeamMembership } from "@/lib/server/teams";
import { updateAppLimitAction } from "./actions";

export const dynamic = "force-dynamic";

function cell(value: string | number | null | undefined): string {
  if (value === null || value === undefined || value === "") return "—";
  return String(value);
}

export default async function UsagePage({
  params,
  searchParams,
}: {
  params: Promise<{ teamId: string }>;
  searchParams: Promise<Record<string, string | string[] | undefined>>;
}) {
  const user = await getSessionUser();
  if (!user) redirect("/sign-in");
  const { teamId } = await params;
  const membership = await getTeamMembership(getDb(), user.id, teamId);
  if (!membership) notFound();
  const rawParams = await searchParams;
  const parsed = parseReportQuery(rawParams);
  const manageBilling = canManageBilling(membership.role);

  let apps: Array<{ id: string; name: string }> = [];
  let usage: UsageReport | null = null;
  let costs: CostReport | null = null;
  let limits: LimitsView | null = null;
  let dollarsDisabled = false;
  let loadError: string | null = null;

  try {
    const { client } = await requireTeamSap(user.id, teamId, "view");
    const appResult = await client.apps.list({ limit: 100 }).catch(() => null);
    apps = appResult?.items ?? [];
    limits = await client.limits
      .get({
        appId: parsed.query.appId,
        userRef: parsed.query.appId ? parsed.query.userReference : undefined,
      })
      .catch(() => null);
    if (parsed.view === "costs") {
      try {
        costs = await client.reporting.costs(parsed.query);
      } catch (error) {
        if (
          error instanceof SapApiError &&
          (error.code === "dollar_amounts_disabled" || error.status === 403)
        ) {
          dollarsDisabled = error.code === "dollar_amounts_disabled";
          if (!dollarsDisabled) throw error;
        } else {
          throw error;
        }
      }
    } else {
      usage = await client.reporting.usage(parsed.query);
    }
  } catch (error) {
    loadError = panelErrorMessage(error);
  }

  const basePath = `/teams/${encodeURIComponent(teamId)}/usage`;
  const csvParams = reportSearchParams(rawParams);
  csvParams.delete("cursor");
  csvParams.set("view", parsed.view);
  const csvHref = `${basePath}/csv?${csvParams.toString()}`;
  const nextReport = costs ?? usage;
  const nextCursor = nextReport?.next_cursor ?? null;
  const nextParams = reportSearchParams(rawParams);
  if (nextCursor) nextParams.set("cursor", nextCursor);

  const tabParams = reportSearchParams(rawParams);
  tabParams.delete("cursor");

  const tenantDimensions = limits?.tenant.map((item) => item.dimension) ?? [];

  return (
    <div className="space-y-6">
      <div>
        <h1 className="text-2xl font-semibold tracking-tight">
          Usage &amp; costs · {membership.teamName}
        </h1>
        <TeamNav teamId={teamId} membership={membership} />
      </div>

      <div className="flex flex-wrap gap-2 text-sm">
        <Link
          href={`${basePath}?${(() => {
            const next = new URLSearchParams(tabParams);
            next.set("view", "usage");
            return next.toString();
          })()}`}
          className={parsed.view === "usage" ? "font-medium text-foreground" : "text-muted-foreground hover:underline"}
        >
          Usage
        </Link>
        <Link
          href={`${basePath}?${(() => {
            const next = new URLSearchParams(tabParams);
            next.set("view", "costs");
            return next.toString();
          })()}`}
          className={parsed.view === "costs" ? "font-medium text-foreground" : "text-muted-foreground hover:underline"}
        >
          Costs
        </Link>
      </div>

      {loadError ? (
        <Alert variant="destructive">
          <AlertTitle>Could not load report</AlertTitle>
          <AlertDescription>{loadError}</AlertDescription>
        </Alert>
      ) : null}

      {dollarsDisabled ? (
        <Alert>
          <AlertTitle>Dollar amounts are disabled</AlertTitle>
          <AlertDescription>
            This deployment reports usage without dollar costs. Use the usage
            report, or ask the deployment operator to enable
            <code> reporting.dollars_enabled</code>.
          </AlertDescription>
        </Alert>
      ) : null}

      <Card>
        <CardHeader>
          <CardTitle>Filters</CardTitle>
          <CardDescription>
            Filter and group usage or costs by time, app, user, recording and
            resource type. Times are UTC.
          </CardDescription>
        </CardHeader>
        <CardContent>
          <form method="get" className="space-y-4">
            <input type="hidden" name="view" value={parsed.view} />
            <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
              <div className="space-y-1">
                <Label htmlFor="report-from">From (UTC)</Label>
                <Input
                  id="report-from"
                  name="from"
                  type="datetime-local"
                  defaultValue={
                    typeof rawParams.from === "string" ? rawParams.from : ""
                  }
                />
              </div>
              <div className="space-y-1">
                <Label htmlFor="report-to">To (UTC)</Label>
                <Input
                  id="report-to"
                  name="to"
                  type="datetime-local"
                  defaultValue={
                    typeof rawParams.to === "string" ? rawParams.to : ""
                  }
                />
              </div>
              <div className="space-y-1">
                <Label htmlFor="report-step">Step</Label>
                <select
                  id="report-step"
                  name="step"
                  defaultValue={parsed.step}
                  className="h-8 w-full rounded-lg border border-input bg-background px-2 text-sm"
                >
                  {REPORT_STEPS.map((step) => (
                    <option key={step} value={step}>
                      {step}
                    </option>
                  ))}
                </select>
              </div>
              <div className="space-y-1">
                <Label htmlFor="report-limit">Limit</Label>
                <Input
                  id="report-limit"
                  name="limit"
                  type="number"
                  min={1}
                  max={1000}
                  defaultValue={parsed.query.limit ?? 100}
                />
              </div>
              <div className="space-y-1">
                <Label htmlFor="report-app">App</Label>
                <select
                  id="report-app"
                  name="app_id"
                  defaultValue={parsed.query.appId ?? ""}
                  className="h-8 w-full rounded-lg border border-input bg-background px-2 text-sm"
                >
                  <option value="">All apps</option>
                  {apps.map((app) => (
                    <option key={app.id} value={app.id}>
                      {app.name}
                    </option>
                  ))}
                </select>
              </div>
              <div className="space-y-1">
                <Label htmlFor="report-user-ref">User reference</Label>
                <Input
                  id="report-user-ref"
                  name="user_reference"
                  defaultValue={parsed.query.userReference ?? ""}
                />
              </div>
              <div className="space-y-1">
                <Label htmlFor="report-user-id">User id</Label>
                <Input
                  id="report-user-id"
                  name="user_id"
                  defaultValue={parsed.query.userId ?? ""}
                />
              </div>
              <div className="space-y-1">
                <Label htmlFor="report-recording">Recording id</Label>
                <Input
                  id="report-recording"
                  name="recording_id"
                  defaultValue={parsed.query.recordingId ?? ""}
                />
              </div>
              <div className="space-y-1">
                <Label htmlFor="report-resource">Resource type</Label>
                <Input
                  id="report-resource"
                  name="resource_type"
                  defaultValue={parsed.query.resourceType ?? ""}
                />
              </div>
              <div className="space-y-1">
                <Label htmlFor="report-operation">Operation</Label>
                <Input
                  id="report-operation"
                  name="operation"
                  defaultValue={parsed.query.operation ?? ""}
                />
              </div>
              <div className="space-y-1">
                <Label htmlFor="report-recorded-from">Recorded from (UTC)</Label>
                <Input
                  id="report-recorded-from"
                  name="recorded_from"
                  type="datetime-local"
                  defaultValue={
                    typeof rawParams.recorded_from === "string"
                      ? rawParams.recorded_from
                      : ""
                  }
                />
              </div>
              <div className="space-y-1">
                <Label htmlFor="report-recorded-to">Recorded to (UTC)</Label>
                <Input
                  id="report-recorded-to"
                  name="recorded_to"
                  type="datetime-local"
                  defaultValue={
                    typeof rawParams.recorded_to === "string"
                      ? rawParams.recorded_to
                      : ""
                  }
                />
              </div>
            </div>
            <fieldset className="space-y-1">
              <legend className="text-sm font-medium">Group by</legend>
              <div className="flex flex-wrap gap-3 text-sm">
                {REPORT_GROUPS.map((group) => (
                  <label key={group} className="flex items-center gap-1.5">
                    <input
                      type="checkbox"
                      name="group_by"
                      value={group}
                      defaultChecked={parsed.groupBy.includes(group)}
                    />
                    <span>{group}</span>
                  </label>
                ))}
              </div>
            </fieldset>
            <div className="flex flex-wrap items-center gap-4">
              <label className="flex items-center gap-2 text-sm">
                <input
                  type="checkbox"
                  name="adjustments_only"
                  value="1"
                  defaultChecked={parsed.query.adjustmentsOnly === true}
                />
                Adjustments only
              </label>
              <button
                type="submit"
                className="rounded-lg bg-primary px-3 py-1.5 text-sm font-medium text-primary-foreground"
              >
                Apply filters
              </button>
              {!dollarsDisabled && !loadError ? (
                <a href={csvHref} className="text-sm text-primary hover:underline">
                  Export {parsed.view} CSV
                </a>
              ) : null}
            </div>
          </form>
        </CardContent>
      </Card>

      {parsed.view === "usage" && usage ? (
        <Card>
          <CardHeader>
            <CardTitle>Usage</CardTitle>
            <CardDescription>
              Grouped by {usage.group_by.join(", ")} with {usage.step} steps.
              {usage.dollars_enabled
                ? ""
                : " Dollar amounts are disabled on this deployment."}
            </CardDescription>
          </CardHeader>
          <CardContent className="overflow-x-auto">
            {usage.rows.length === 0 ? (
              <p className="text-sm text-muted-foreground">No usage rows.</p>
            ) : (
              <table className="w-full text-left text-xs">
                <thead className="text-muted-foreground">
                  <tr>
                    <th className="p-2">Bucket</th>
                    <th className="p-2">App</th>
                    <th className="p-2">User</th>
                    <th className="p-2">Recording</th>
                    <th className="p-2">Resource</th>
                    <th className="p-2">Quantity</th>
                    <th className="p-2">Adjustment</th>
                    <th className="p-2">Flags</th>
                    <th className="p-2">Recorded</th>
                  </tr>
                </thead>
                <tbody>
                  {usage.rows.map((row, index) => (
                    <tr key={index} className="border-t border-border">
                      <td className="p-2">{cell(row.bucket_start)}</td>
                      <td className="p-2">{cell(row.app_id)}</td>
                      <td className="p-2">
                        {cell(row.user_reference ?? row.user_id)}
                      </td>
                      <td className="p-2">{cell(row.recording_id)}</td>
                      <td className="p-2">{cell(row.resource_type)}</td>
                      <td className="p-2">{cell(row.quantity)}</td>
                      <td className="p-2">
                        {cell(row.adjustment_quantity)} ({row.adjustments_count})
                      </td>
                      <td className="p-2">
                        {row.estimated ? (
                          <Badge variant="secondary">estimated</Badge>
                        ) : (
                          "—"
                        )}
                      </td>
                      <td className="p-2">
                        {formatDateTime(row.latest_recorded_at)}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
            {nextCursor ? (
              <Link
                href={`${basePath}?${nextParams.toString()}`}
                className="mt-3 inline-block text-sm text-primary hover:underline"
              >
                Next page
              </Link>
            ) : null}
          </CardContent>
        </Card>
      ) : null}

      {parsed.view === "costs" && costs ? (
        <Card>
          <CardHeader>
            <CardTitle>Costs</CardTitle>
            <CardDescription>
              Tenant prices including markup, grouped by{" "}
              {costs.group_by.join(", ")} with {costs.step} steps. Exact decimal
              strings are shown without display rounding.
            </CardDescription>
          </CardHeader>
          <CardContent className="overflow-x-auto">
            {costs.rows.length === 0 ? (
              <p className="text-sm text-muted-foreground">No cost rows.</p>
            ) : (
              <table className="w-full text-left text-xs">
                <thead className="text-muted-foreground">
                  <tr>
                    <th className="p-2">Bucket</th>
                    <th className="p-2">App</th>
                    <th className="p-2">User</th>
                    <th className="p-2">Recording</th>
                    <th className="p-2">Resource</th>
                    <th className="p-2">Quantity</th>
                    <th className="p-2">Amount</th>
                    <th className="p-2">Adjustments</th>
                    <th className="p-2">Flags</th>
                    <th className="p-2">Recorded</th>
                  </tr>
                </thead>
                <tbody>
                  {costs.rows.map((row, index) => (
                    <tr key={index} className="border-t border-border">
                      <td className="p-2">{cell(row.bucket_start)}</td>
                      <td className="p-2">{cell(row.app_id)}</td>
                      <td className="p-2">
                        {cell(row.user_reference ?? row.user_id)}
                      </td>
                      <td className="p-2">{cell(row.recording_id)}</td>
                      <td className="p-2">{cell(row.resource_type)}</td>
                      <td className="p-2">{cell(row.quantity)}</td>
                      <td className="p-2">{formatUsd(row.amount_usd)}</td>
                      <td className="p-2">
                        {formatUsd(row.adjustments_usd)} ({row.adjustments_count})
                      </td>
                      <td className="p-2 space-x-1">
                        {row.provisional ? (
                          <Badge variant="secondary">provisional</Badge>
                        ) : null}
                        {row.unpriced ? (
                          <Badge variant="outline">unpriced</Badge>
                        ) : null}
                      </td>
                      <td className="p-2">
                        {formatDateTime(row.latest_recorded_at)}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
            {nextCursor ? (
              <Link
                href={`${basePath}?${nextParams.toString()}`}
                className="mt-3 inline-block text-sm text-primary hover:underline"
              >
                Next page
              </Link>
            ) : null}
          </CardContent>
        </Card>
      ) : null}

      {limits ? (
        <Card>
          <CardHeader>
            <CardTitle>Current limits</CardTitle>
            <CardDescription>
              Tenant limits and, when filtered by app, the selected app and user
              overrides with current use.
            </CardDescription>
          </CardHeader>
          <CardContent className="space-y-4">
            {[
              ["Tenant", limits.tenant],
              ["App", limits.app ?? []],
              ["User", limits.user ?? []],
            ].map(([label, rows]) =>
              Array.isArray(rows) && rows.length > 0 ? (
                <div key={String(label)} className="space-y-1">
                  <h3 className="text-sm font-medium">{String(label)}</h3>
                  <div className="overflow-x-auto">
                    <table className="w-full text-left text-xs">
                      <thead className="text-muted-foreground">
                        <tr>
                          <th className="p-1.5">Dimension</th>
                          <th className="p-1.5">Limit</th>
                          <th className="p-1.5">Used</th>
                          <th className="p-1.5">Reserved</th>
                        </tr>
                      </thead>
                      <tbody>
                        {(rows as LimitsView["tenant"]).map((item) => (
                          <tr key={item.dimension} className="border-t border-border">
                            <td className="p-1.5">{item.dimension}</td>
                            <td className="p-1.5">
                              {item.limit_value === null ||
                              item.limit_value === -1
                                ? "unlimited"
                                : item.limit_value}
                            </td>
                            <td className="p-1.5">{item.used}</td>
                            <td className="p-1.5">{item.reserved}</td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                </div>
              ) : null,
            )}

            {manageBilling && parsed.query.appId ? (
              <>
                <Separator />
                <div className="space-y-2">
                  <h3 className="text-sm font-medium">
                    Lower an app or user limit
                  </h3>
                  <FormPanel
                    action={updateAppLimitAction}
                    submitLabel="Update limit"
                    pendingLabel="Updating…"
                  >
                    <input type="hidden" name="teamId" value={teamId} />
                    <input
                      type="hidden"
                      name="appId"
                      value={parsed.query.appId}
                    />
                    <div className="grid gap-3 sm:grid-cols-3">
                      <div className="space-y-1">
                        <Label htmlFor="limit-dimension">Dimension</Label>
                        <Input
                          id="limit-dimension"
                          name="dimension"
                          list="limit-dimensions"
                          defaultValue={tenantDimensions[0] ?? "concurrent_jobs"}
                          required
                        />
                        <datalist id="limit-dimensions">
                          {tenantDimensions.map((dimension) => (
                            <option key={dimension} value={dimension} />
                          ))}
                        </datalist>
                      </div>
                      <div className="space-y-1">
                        <Label htmlFor="limit-user-ref">
                          User reference (optional)
                        </Label>
                        <Input id="limit-user-ref" name="userRef" />
                      </div>
                      <div className="space-y-1">
                        <Label htmlFor="limit-value">Limit value</Label>
                        <Input
                          id="limit-value"
                          name="limitValue"
                          type="number"
                          required
                        />
                      </div>
                    </div>
                  </FormPanel>
                </div>
              </>
            ) : null}
          </CardContent>
        </Card>
      ) : null}
    </div>
  );
}
