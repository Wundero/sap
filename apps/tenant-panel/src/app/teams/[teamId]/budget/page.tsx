import { notFound, redirect } from "next/navigation";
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
import { formatDateTime, formatUsd } from "@/lib/format";
import { getDb } from "@/lib/server/db";
import { panelErrorMessage, requireTeamSap } from "@/lib/server/panel-api";
import { getSessionUser } from "@/lib/server/session";
import { canManageBilling, getTeamMembership } from "@/lib/server/teams";
import {
  removeTenantLimitAction,
  setBudgetAlertsAction,
  setTenantLimitAction,
} from "./actions";

export const dynamic = "force-dynamic";

export default async function BudgetPage({
  params,
}: {
  params: Promise<{ teamId: string }>;
}) {
  const user = await getSessionUser();
  if (!user) redirect("/sign-in");
  const { teamId } = await params;
  const membership = await getTeamMembership(getDb(), user.id, teamId);
  if (!membership) notFound();
  const manage = canManageBilling(membership.role);

  let limit = null;
  let alerts = null;
  let history = null;
  let loadError: string | null = null;
  try {
    const { client } = await requireTeamSap(user.id, teamId, "view");
    const [limitResult, alertsResult, historyResult] = await Promise.all([
      client.spend.get(),
      client.spend.getAlerts(),
      client.spend.alertHistory(),
    ]);
    limit = limitResult;
    alerts = alertsResult;
    history = historyResult;
  } catch (error) {
    loadError = panelErrorMessage(error);
  }

  const period = alerts?.period ?? limit?.period ?? null;
  const currentSpend = alerts?.current_spend_usd ?? limit?.current_spend_usd;
  const adminLimit = alerts?.admin_limit_usd ?? limit?.admin_limit_usd;
  const tenantLimit = alerts?.tenant_limit_usd ?? limit?.tenant_limit_usd;
  const effectiveLimit = alerts?.effective_limit_usd ?? limit?.effective_limit_usd;
  const reservedSpend = alerts?.reserved_spend_usd ?? limit?.reserved_spend_usd;
  const pendingPeriod = limit?.pending_period ?? null;

  return (
    <div className="space-y-6">
      <div>
        <h1 className="text-2xl font-semibold tracking-tight">
          Budget · {membership.teamName}
        </h1>
        <TeamNav teamId={teamId} membership={membership} />
      </div>

      {loadError ? (
        <Alert variant="destructive">
          <AlertTitle>Could not load budget</AlertTitle>
          <AlertDescription>{loadError}</AlertDescription>
        </Alert>
      ) : null}

      {limit && alerts ? (
        <>
          <div className="grid gap-4 sm:grid-cols-2 lg:grid-cols-4">
            <Card>
              <CardHeader>
                <CardDescription>Current period spend</CardDescription>
                <CardTitle className="text-2xl">
                  {formatUsd(currentSpend)}
                </CardTitle>
              </CardHeader>
              <CardContent className="text-xs text-muted-foreground">
                Reserved: {formatUsd(reservedSpend)}
              </CardContent>
            </Card>
            <Card>
              <CardHeader>
                <CardDescription>Next reset</CardDescription>
                <CardTitle className="text-base">
                  {formatDateTime(period?.next_reset_at)}
                </CardTitle>
              </CardHeader>
              <CardContent className="text-xs text-muted-foreground">
                {period
                  ? `${period.length} ${period.unit} period · started ${formatDateTime(period.period_start)}`
                  : ""}
              </CardContent>
            </Card>
            <Card>
              <CardHeader>
                <CardDescription>Admin maximum</CardDescription>
                <CardTitle className="text-xl">
                  {adminLimit === null
                    ? "No admin limit"
                    : formatUsd(adminLimit)}
                </CardTitle>
              </CardHeader>
              <CardContent className="text-xs text-muted-foreground">
                Effective limit:{" "}
                {effectiveLimit === null
                  ? "unlimited"
                  : formatUsd(effectiveLimit)}
              </CardContent>
            </Card>
            <Card>
              <CardHeader>
                <CardDescription>Tenant limit</CardDescription>
                <CardTitle className="text-xl">
                  {tenantLimit === null
                    ? "Not set"
                    : formatUsd(tenantLimit)}
                </CardTitle>
              </CardHeader>
              <CardContent className="text-xs text-muted-foreground">
                {pendingPeriod
                  ? `Pending ${pendingPeriod.length} ${pendingPeriod.unit} period at ${formatDateTime(pendingPeriod.effective_at)}`
                  : "No pending period change"}
              </CardContent>
            </Card>
          </div>

          {manage ? (
            <Card>
              <CardHeader>
                <CardTitle>Tenant spend limit</CardTitle>
                <CardDescription>
                  Set or remove the tenant&apos;s own limit. SAP keeps the
                  administrative maximum authoritative.
                </CardDescription>
              </CardHeader>
              <CardContent className="space-y-4">
                <FormPanel
                  action={setTenantLimitAction}
                  submitLabel="Save tenant limit"
                  pendingLabel="Saving…"
                >
                  <input type="hidden" name="teamId" value={teamId} />
                  <div className="grid gap-3 sm:grid-cols-2">
                    <div className="space-y-1">
                      <Label htmlFor="tenant-limit">Limit in USD</Label>
                      <Input
                        id="tenant-limit"
                        name="limitUsd"
                        inputMode="decimal"
                        defaultValue={tenantLimit ?? ""}
                        placeholder="Leave blank to remove"
                      />
                    </div>
                    <div className="space-y-1">
                      <Label htmlFor="limit-reason">Reason (optional)</Label>
                      <Input id="limit-reason" name="reason" />
                    </div>
                  </div>
                </FormPanel>
                <Separator />
                <FormPanel
                  action={removeTenantLimitAction}
                  submitLabel="Remove tenant limit"
                  pendingLabel="Removing…"
                >
                  <input type="hidden" name="teamId" value={teamId} />
                </FormPanel>
              </CardContent>
            </Card>
          ) : (
            <Alert>
              <AlertTitle>Read-only budget access</AlertTitle>
              <AlertDescription>
                Owners and billing members can change limits and alerts. Your
                role is <Badge variant="secondary">{membership.role}</Badge>.
              </AlertDescription>
            </Alert>
          )}

          <Card>
            <CardHeader>
              <CardTitle>Budget alert amounts</CardTitle>
              <CardDescription>
                Alerts above the effective limit are inactive until the limit
                rises or the amount is lowered.
              </CardDescription>
            </CardHeader>
            <CardContent className="space-y-4">
              {alerts.alerts.length === 0 ? (
                <p className="text-sm text-muted-foreground">
                  No alert amounts configured.
                </p>
              ) : (
                <div className="flex flex-wrap gap-2">
                  {alerts.alerts.map((alert) => (
                    <div
                      key={alert.amount_usd}
                      className="flex items-center gap-2 rounded-lg border border-border px-3 py-2 text-sm"
                    >
                      <span className="font-medium">
                        {formatUsd(alert.amount_usd)}
                      </span>
                      {alert.active ? (
                        <Badge>active</Badge>
                      ) : (
                        <Badge variant="secondary">inactive</Badge>
                      )}
                    </div>
                  ))}
                </div>
              )}
              {manage ? (
                <>
                  <Separator />
                  <FormPanel
                    action={setBudgetAlertsAction}
                    submitLabel="Save alert amounts"
                    pendingLabel="Saving…"
                  >
                    <input type="hidden" name="teamId" value={teamId} />
                    <div className="grid gap-3 sm:grid-cols-2">
                      <div className="space-y-1">
                        <Label htmlFor="alert-amounts">
                          Alert amounts in USD (comma-separated)
                        </Label>
                        <Input
                          id="alert-amounts"
                          name="alertAmounts"
                          defaultValue={alerts.alerts
                            .map((alert) => alert.amount_usd)
                            .join(", ")}
                        />
                      </div>
                      <div className="space-y-1">
                        <Label htmlFor="alert-reason">Reason (optional)</Label>
                        <Input id="alert-reason" name="reason" />
                      </div>
                    </div>
                  </FormPanel>
                </>
              ) : null}
            </CardContent>
          </Card>

          <Card>
            <CardHeader>
              <CardTitle>Alert history</CardTitle>
              <CardDescription>
                Thresholds and limit-reached alerts already sent this period and
                earlier.
              </CardDescription>
            </CardHeader>
            <CardContent>
              {!history || history.items.length === 0 ? (
                <p className="text-sm text-muted-foreground">
                  No alerts have fired yet.
                </p>
              ) : (
                <div className="space-y-2 text-sm">
                  {history.items.map((item) => (
                    <div
                      key={item.id}
                      className="flex flex-wrap items-center gap-2 border-b border-border pb-2 last:border-b-0 last:pb-0"
                    >
                      <Badge variant="secondary">{item.kind}</Badge>
                      <span>
                        {item.threshold_usd
                          ? `Threshold ${formatUsd(item.threshold_usd)}`
                          : `Limit ${formatUsd(item.limit_usd)}`}
                      </span>
                      <span className="text-xs text-muted-foreground">
                        spend {formatUsd(item.current_spend_usd)} ·{" "}
                        {formatDateTime(item.triggered_at)}
                      </span>
                    </div>
                  ))}
                </div>
              )}
            </CardContent>
          </Card>
        </>
      ) : null}
    </div>
  );
}
